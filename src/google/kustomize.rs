//! In-process Kustomize builds for local, non-executable resources.
mod generators;
mod overlay;
mod patches;
mod replacements;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::{local, read_bytes, yaml};
use crate::google::CliOutput;
use crate::ipc::Json;

pub(super) fn directory<'a>(name: &str, args: &'a [String]) -> Option<&'a str> {
    let verb = if name == "kubectl" {
        "kustomize"
    } else {
        "build"
    };
    if args.first()? != verb || args.len() > 2 {
        return None;
    }
    let dir = args.get(1).map(String::as_str).unwrap_or(".");
    (!dir.is_empty() && !dir.starts_with('-') && !dir.contains("://")).then_some(dir)
}

fn valid_fields(v: &Json, keys: &[&str]) -> Option<()> {
    v.as_object()?
        .iter()
        .all(|(k, _)| keys.contains(&k.as_str()))
        .then_some(())
}
fn object_mut(v: &mut Json) -> Option<&mut Vec<(String, Json)>> {
    if let Json::Object(fields) = v {
        Some(fields)
    } else {
        None
    }
}
fn set(v: &mut Json, key: &str, value: Json) -> Option<()> {
    let fields = object_mut(v)?;
    if let Some((_, old)) = fields.iter_mut().find(|(k, _)| k == key) {
        *old = value
    } else {
        fields.push((key.into(), value))
    }
    Some(())
}

struct Image<'a> {
    name: &'a str,
    replacement: Option<&'a str>,
    tag: Option<&'a str>,
    digest: Option<&'a str>,
}
impl<'a> Image<'a> {
    fn parse(v: &'a Json) -> Option<Self> {
        valid_fields(v, &["name", "newName", "newTag", "digest"])?;
        let name = v.get_str("name")?;
        if name.is_empty() || name.contains(['@', '*', '?', '[', ']']) {
            return None;
        }
        for k in ["newName", "newTag", "digest"] {
            if v.get(k).is_some() && v.get_str(k).is_none_or(str::is_empty) {
                return None;
            }
        }
        let tag = v.get_str("newTag");
        let digest = v.get_str("digest");
        if tag.is_some() && digest.is_some() {
            return None;
        }
        Some(Self {
            name,
            replacement: v.get_str("newName"),
            tag,
            digest,
        })
    }
    fn transform(&self, old: &mut String) {
        let Some(suffix) = old.strip_prefix(self.name) else {
            return;
        };
        if !suffix.is_empty() && !suffix.starts_with([':', '@']) {
            return;
        }
        let name = self.replacement.unwrap_or(self.name);
        *old = if let Some(tag) = self.tag {
            format!("{name}:{tag}")
        } else if let Some(digest) = self.digest {
            format!("{name}@{digest}")
        } else {
            format!("{name}{suffix}")
        };
    }
}

fn update_images(v: &mut Json, images: &[Image<'_>]) -> Option<()> {
    match v {
        Json::Object(fields) => {
            for (key, value) in fields {
                if matches!(key.as_str(), "containers" | "initContainers") {
                    let Json::Array(containers) = value else {
                        return None;
                    };
                    for container in containers {
                        for (k, v) in object_mut(container)? {
                            if k == "image" {
                                let Json::Str(image) = v else { return None };
                                for transform in images {
                                    transform.transform(image)
                                }
                            }
                        }
                    }
                } else {
                    update_images(value, images)?
                }
            }
        }
        Json::Array(a) => {
            for item in a {
                update_images(item, images)?
            }
        }
        _ => {}
    }
    Some(())
}

// Legacy order in Kustomize 5.8. Unranked resources are ordered by
// group/version/kind, with the empty core group sorting last.
const ORDER: &[&str] = &[
    "Namespace",
    "ServiceAccount",
    "Role",
    "ClusterRole",
    "ConfigMap",
    "Secret",
    "Service",
    "PersistentVolume",
    "PersistentVolumeClaim",
    "Deployment",
    "StatefulSet",
    "CronJob",
    "PodDisruptionBudget",
];

type Identity = (String, String, String, String);

fn identity(v: &Json) -> Option<Identity> {
    let kind = v.get_str("kind")?;
    let group = v
        .get_str("apiVersion")?
        .split_once('/')
        .map(|(g, _)| g)
        .unwrap_or("");
    let meta = v.get("metadata")?;
    let name = meta.get_str("name")?;
    if name.is_empty()
        || kind.is_empty()
        || name.len() > 253
        || meta
            .get("namespace")
            .is_some_and(|v| v.as_str().is_none_or(|ns| ns.len() > 63))
    {
        return None;
    }
    Some((
        group.into(),
        kind.into(),
        meta.get_str("namespace").unwrap_or("").into(),
        name.into(),
    ))
}

fn transform(config: &Json, docs: &mut [Json]) -> Option<()> {
    let images = config
        .get("images")
        .map_or(Some(&[][..]), Json::as_array)?
        .iter()
        .map(Image::parse)
        .collect::<Option<Vec<_>>>()?;
    let namespace = match config.get("namespace") {
        None => None,
        Some(v) => Some(v.as_str()?),
    };
    let mut ids = HashSet::new();
    for doc in docs {
        let (_, kind, _, _) = identity(doc)?;
        if !matches!(
            (doc.get_str("apiVersion")?, kind.as_str()),
            (
                "v1",
                "Namespace"
                    | "ServiceAccount"
                    | "ConfigMap"
                    | "Secret"
                    | "Service"
                    | "PersistentVolume"
                    | "PersistentVolumeClaim"
                    | "Pod"
            ) | ("apps/v1", "Deployment" | "StatefulSet" | "DaemonSet")
                | ("batch/v1", "Job" | "CronJob")
                | ("networking.k8s.io/v1", "Ingress" | "NetworkPolicy")
                | (
                    "autoscaling/v1" | "autoscaling/v2",
                    "HorizontalPodAutoscaler"
                )
                | ("policy/v1", "PodDisruptionBudget")
                | ("rbac.authorization.k8s.io/v1", "Role" | "ClusterRole")
        ) {
            return None;
        }
        if let Some(ns) = namespace.filter(|s| !s.is_empty()) {
            let meta = &mut object_mut(doc)?
                .iter_mut()
                .find(|(k, _)| k == "metadata")?
                .1;
            match kind.as_str() {
                "Namespace" => set(meta, "name", Json::Str(ns.into()))?,
                "PersistentVolume" | "ClusterRole" => {}
                _ => set(meta, "namespace", Json::Str(ns.into()))?,
            }
        }
        if !images.is_empty() {
            update_images(doc, &images)?
        }
        if !ids.insert(identity(doc)?) {
            return None;
        }
    }
    Some(())
}

struct Loader {
    remaining: u64,
    copy_budget: usize,
    dirs: HashSet<PathBuf>,
    files: usize,
}

impl Loader {
    fn bytes(&mut self, path: &Path) -> Option<Vec<u8>> {
        self.files += 1;
        if self.files > 1024 {
            return None;
        }
        let data = read_bytes(path, self.remaining)?;
        self.remaining -= data.len() as u64;
        Some(data)
    }
    fn read(&mut self, path: &Path) -> Option<String> {
        let bytes = self.bytes(path)?;
        if bytes.contains(&0) {
            return None;
        }
        String::from_utf8(bytes).ok()
    }
    fn local_path(dir: &Path, path: &str) -> Option<PathBuf> {
        if path.is_empty() || Path::new(path).is_absolute() || path.contains([':', '?', '#']) {
            return None;
        }
        let file = dir.join(path).canonicalize().ok()?;
        file.starts_with(dir).then_some(file)
    }

    fn local_file(&mut self, dir: &Path, path: &str) -> Option<String> {
        self.read(&Self::local_path(dir, path)?)
    }

    // The input byte limit alone is insufficient when one large annotation
    // gets copied to thousands of templates. Charge the upper bound of each
    // repeated transform before cloning it, across all overlay levels.
    fn charge_transforms(&mut self, config: &Json, docs: &[Json]) -> Option<()> {
        fn slots(v: &Json, keys: &[&str]) -> usize {
            match v {
                Json::Array(a) => a.iter().map(|item| slots(item, keys)).sum(),
                Json::Object(m) => m
                    .iter()
                    .map(|(k, v)| usize::from(keys.contains(&k.as_str())) + slots(v, keys))
                    .sum(),
                _ => 0,
            }
        }
        for key in [
            "labels",
            "commonAnnotations",
            "images",
            "namespace",
            "namePrefix",
            "nameSuffix",
        ] {
            let Some(value) = config.get(key) else {
                continue;
            };
            let extra: &[&str] = match key {
                "labels" => &["labelSelector"],
                "images" => &["image"],
                "namePrefix" | "nameSuffix" => &[
                    "name",
                    "secretName",
                    "claimName",
                    "serviceName",
                    "serviceAccountName",
                ],
                _ => &[],
            };
            let fixed = match key {
                "labels" => 3,
                "commonAnnotations" => 2,
                "images" => 0,
                _ => 1,
            };
            let mut count = docs.len().checked_mul(fixed)?;
            if !extra.is_empty() {
                count += docs.iter().map(|v| slots(v, extra)).sum::<usize>()
            }
            let cost = value.to_json_string().len().checked_mul(count)?;
            self.copy_budget = self.copy_budget.checked_sub(cost)?;
        }
        Some(())
    }

    fn load(&mut self, dir: &Path, depth: usize) -> Option<(Vec<Json>, Vec<usize>)> {
        let mut docs = Vec::new();
        let mut generated = Vec::new();
        self.accumulate(dir, depth, false, &mut docs, &mut generated)?;
        Some((docs, generated))
    }

    /// Bases build an independent set. A Component reuses the caller's
    /// resources, including any previously processed sibling components.
    fn accumulate(
        &mut self,
        dir: &Path,
        depth: usize,
        component: bool,
        docs: &mut Vec<Json>,
        generated: &mut Vec<usize>,
    ) -> Option<()> {
        if depth > 16 || !self.dirs.insert(dir.to_path_buf()) {
            return None;
        }
        let mut files = ["kustomization.yaml", "kustomization.yml", "Kustomization"]
            .into_iter()
            .map(|f| dir.join(f))
            .filter(|p| p.exists());
        let file = files.next()?.canonicalize().ok()?;
        if files.next().is_some() || !file.starts_with(dir) {
            return None;
        }
        let config = yaml::local_single(&self.read(&file)?)?;
        valid_fields(
            &config,
            &[
                "apiVersion",
                "kind",
                "resources",
                "images",
                "namespace",
                "namePrefix",
                "nameSuffix",
                "labels",
                "commonAnnotations",
                "replicas",
                "patches",
                "configMapGenerator",
                "secretGenerator",
                "generatorOptions",
                "components",
                "replacements",
            ],
        )?;
        let (version, kind) = if component {
            ("kustomize.config.k8s.io/v1alpha1", "Component")
        } else {
            ("kustomize.config.k8s.io/v1beta1", "Kustomization")
        };
        for (key, expected) in [("apiVersion", version), ("kind", kind)] {
            if (component || config.get(key).is_some()) && config.get_str(key) != Some(expected) {
                return None;
            }
        }
        let resources = config
            .get("resources")
            .map_or(Some(&[][..]), Json::as_array)?;
        if !component
            && config.get("components").is_none()
            && config.get("resources").is_none()
            && config.get("configMapGenerator").is_none()
            && config.get("secretGenerator").is_none()
        {
            return None;
        }
        for resource in resources {
            let raw = resource.as_str()?;
            if raw.is_empty() || Path::new(raw).is_absolute() || raw.contains([':', '?', '#']) {
                return None;
            }
            let path = dir.join(raw).canonicalize().ok()?;
            if path.is_dir() {
                // A base may live next to the overlay. Files still have to
                // remain under the root of their own kustomization.
                let (nested, hashed) = self.load(&path, depth + 1)?;
                generated.extend(hashed.into_iter().map(|idx| docs.len() + idx));
                docs.extend(nested);
            } else {
                if !path.starts_with(dir) {
                    return None;
                }
                let content = self.read(&path)?;
                if content.trim_start().starts_with('{') {
                    docs.push(yaml::single(&content)?)
                } else {
                    docs.extend(yaml::local_documents(&content)?)
                }
            }
        }
        generators::generate(self, dir, &config, docs, generated)?;
        for item in config
            .get("components")
            .map_or(Some(&[][..]), Json::as_array)?
        {
            let raw = item.as_str()?;
            if raw.is_empty() || Path::new(raw).is_absolute() || raw.contains([':', '?', '#']) {
                return None;
            }
            let component_dir = dir.join(raw).canonicalize().ok()?;
            if !component_dir.starts_with(dir) {
                return None;
            }
            self.accumulate(&component_dir, depth + 1, true, docs, generated)?;
        }
        patches::run(self, dir, &config, docs)?;
        self.charge_transforms(&config, docs)?;
        let before = if config.get("replacements").is_some() {
            docs.iter().map(identity).collect::<Option<Vec<_>>>()?
        } else {
            Vec::new()
        };
        transform(&config, docs)?;
        overlay::apply(&config, docs)?;
        replacements::run(self, dir, &config, docs, &before)
    }
}

pub(super) fn build(dir: &str) -> Option<CliOutput> {
    let root = Path::new(dir).canonicalize().ok()?;
    let mut loader = Loader {
        remaining: 8 * 1024 * 1024,
        copy_budget: 8 * 1024 * 1024,
        dirs: HashSet::new(),
        files: 0,
    };
    let (mut docs, generated) = loader.load(&root, 0)?;
    generators::finalize(&mut docs, generated)?;
    docs.sort_by_cached_key(|doc| {
        let (group, kind, ns, name) = identity(doc).expect("loader validated resource identity");
        (
            ORDER.iter().position(|k| k == &kind).unwrap_or(ORDER.len()),
            group.is_empty(),
            group,
            doc.get_str("apiVersion").unwrap_or_default().to_owned(),
            kind,
            ns,
            name,
        )
    });
    let mut out = String::new();
    for (i, doc) in docs.iter().enumerate() {
        if i > 0 {
            out.push_str("---\n")
        }
        yaml::render(doc, &mut out)?;
    }
    Some(local(0, out, String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn obj(s: &str) -> Json {
        Json::parse(s).unwrap()
    }

    #[test]
    fn image_tags_digests_and_invalid_overrides() {
        for bad in [
            r#"{"name":"nginx","newTag":"v2","digest":"a"}"#,
            r#"{"name":"nginx","newTag":2}"#,
            r#"{"name":"*"}"#,
            r#"{"name":"x","custom":true}"#,
        ] {
            assert!(Image::parse(&obj(bad)).is_none());
        }
        let cfg = obj(r#"{"name":"reg:5000/path/app","newName":"mirror/app"}"#);
        let i = Image::parse(&cfg).unwrap();
        for (input, want) in [
            ("reg:5000/path/app:3", "mirror/app:3"),
            ("reg:5000/path/app@sha256:abcd", "mirror/app@sha256:abcd"),
            ("reg:5000/path/app-dev:3", "reg:5000/path/app-dev:3"),
            ("app", "app"),
        ] {
            let mut v = input.to_owned();
            i.transform(&mut v);
            assert_eq!(v, want);
        }
        let mut list = obj(r#"[{"containers":[{"name":"x","image":"reg:5000/path/app:v1"}]}]"#);
        update_images(&mut list, &[i]).unwrap();
        assert!(list.to_json_string().contains("mirror/app:v1"));
        for input in [
            r#"{"initContainers":123}"#,
            r#"{"containers":[{"image":true}]}"#,
            r#"{"containers":[1]}"#,
        ] {
            assert!(update_images(&mut obj(input), &[]).is_none());
        }
    }

    #[test]
    fn namespace_transform_checks_identity_and_scope() {
        let cfg = obj(r#"{"namespace":"prod"}"#);
        let mut docs = vec![
            obj(r#"{"apiVersion":"v1","kind":"PersistentVolume","metadata":{"name":"pv"}}"#),
            obj(
                r#"{"apiVersion":"v1","kind":"Service","metadata":{"name":"svc","namespace":"old"}}"#,
            ),
        ];
        transform(&cfg, &mut docs).unwrap();
        assert!(docs[0].get("metadata").unwrap().get("namespace").is_none());
        assert_eq!(
            docs[1].get("metadata").unwrap().get_str("namespace"),
            Some("prod")
        );
        docs.push(docs[1].clone());
        assert!(transform(&cfg, &mut docs).is_none());
        for bad in [
            r#"{"apiVersion":"unknown/v1","kind":"Widget","metadata":{"name":"x"}}"#,
            r#"{"apiVersion":"v1","kind":"NotSupported","metadata":{"name":"x"}}"#,
            r#"{"apiVersion":"v1","kind":"Service","metadata":{"name":""}}"#,
        ] {
            assert!(transform(&cfg, &mut [obj(bad)]).is_none());
        }
        assert!(set(&mut Json::Null, "key", Json::Null).is_none());
        assert!(directory("kubectl", &["build".into()]).is_none());
        assert!(directory(
            "kustomize",
            &["build".into(), "dir".into(), "--enable-helm".into()]
        )
        .is_none());
    }
}
