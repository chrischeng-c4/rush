//! Cloud SDK's raw representation is still converted through its API type
//! system. Only timestamp fields from the schema are normalized. User labels
//! and object metadata may contain arbitrary lookalike date strings.
use super::daemon::{date, number};
use crate::google::{
    field,
    http::{Error, Response},
};
use crate::ipc::Json;

fn raw_time(s: &str) -> Option<String> {
    let value = s.strip_suffix('Z')?;
    let (seconds, digits) = value.split_once('.').unwrap_or((value, ""));
    if seconds.len() != 19 || !seconds.is_ascii() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let micros = format!("{:0<6}", &digits[..digits.len().min(6)]);
    if micros == "000000" {
        Some(format!("{seconds}+00:00"))
    } else {
        Some(format!("{seconds}.{micros}+00:00"))
    }
}

fn timestamps(obj: &mut Json) -> Option<()> {
    let Json::Object(fields) = obj else {
        return None;
    };
    for (k, v) in fields {
        match k.as_str() {
            "timeCreated"
            | "timeDeleted"
            | "updated"
            | "timeStorageClassUpdated"
            | "retentionExpirationTime"
            | "customTime"
            | "lockedTime"
            | "effectiveTime"
            | "toggleTime"
            | "terminalStorageClassUpdateTime"
            | "hardDeleteTime"
            | "softDeleteTime" => {
                *v = Json::Str(raw_time(v.as_str()?)?);
            }
            "softDeletePolicy"
            | "iamConfiguration"
            | "bucketPolicyOnly"
            | "uniformBucketLevelAccess"
            | "autoclass"
            | "retentionPolicy" => timestamps(v)?,
            _ => {}
        }
    }
    Some(())
}

pub(super) fn raw(mut value: Json) -> Option<Json> {
    timestamps(&mut value)?;
    Some(value)
}

fn bucket(v: Json) -> Option<Json> {
    let mut fields = Vec::new();
    let v = raw(v)?;
    let name = v.get_str("name")?;
    field(&mut fields, "storage_url", &format!("gs://{name}/"));
    for (k, value) in v.as_object()? {
        let key = match k.as_str() {
            "name" | "location" | "labels" | "rpo" | "autoclass" | "acl" => k,
            "locationType" => "location_type",
            "storageClass" => "default_storage_class",
            "defaultObjectAcl" => "default_acl",
            "logging" => "logging_config",
            "lifecycle" => "lifecycle_config",
            "cors" => "cors_config",
            "softDeletePolicy" => "soft_delete_policy",
            "iamConfiguration" => {
                if let Some(acl) = value.get("uniformBucketLevelAccess") {
                    fields.push((
                        "uniform_bucket_level_access".into(),
                        Json::Bool(acl.get_bool("enabled")?),
                    ));
                }
                if let Some(mode) = value.get_str("publicAccessPrevention") {
                    field(&mut fields, "public_access_prevention", mode);
                }
                continue;
            }
            "versioning" | "billing" => {
                let (source, target) = if k == "versioning" {
                    ("enabled", "versioning_enabled")
                } else {
                    ("requesterPays", "requester_pays")
                };
                fields.push((target.into(), Json::Bool(value.get_bool(source)?)));
                continue;
            }
            "metageneration" => {
                fields.push((k.clone(), Json::Int(number(value)?)));
                continue;
            }
            "timeCreated" | "updated" => {
                let target = if k == "timeCreated" {
                    "creation_time"
                } else {
                    "update_time"
                };
                let ts = value.as_str()?.strip_suffix("+00:00")?;
                field(&mut fields, target, &date(&format!("{ts}Z"), false)?);
                continue;
            }
            "id" | "kind" | "selfLink" | "projectNumber" | "etag" | "hierarchicalNamespace" => {
                continue
            }
            "defaultEventBasedHold" if value.as_bool() == Some(false) => continue,
            // Unverified settings must be rendered by the original SDK.
            _ => return None,
        };
        fields.push((key.into(), value.clone()));
    }
    Some(Json::Object(fields))
}

pub(crate) fn buckets(items: Vec<Json>, as_raw: bool) -> Response<Json> {
    let convert = if as_raw { raw } else { bucket };
    items
        .into_iter()
        .map(convert)
        .collect::<Option<Vec<_>>>()
        .map(Json::Array)
        .ok_or_else(Error::invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sdk_time_and_bucket_properties() {
        assert_eq!(
            raw_time("2026-01-02T03:04:05.000Z").unwrap(),
            "2026-01-02T03:04:05+00:00"
        );
        assert_eq!(
            raw_time("2026-01-02T03:04:05.12Z").unwrap(),
            "2026-01-02T03:04:05.120000+00:00"
        );
        for bad in ["missing", "not-a-dateZ", "2026-01-02T03:04:05.XZ"] {
            assert_eq!(raw_time(bad), None);
        }
        let item=Json::parse(r#"{
            "name":"demo","labels":{"updated":"not a timestamp"},"locationType":"multi-region",
            "storageClass":"STANDARD","defaultObjectAcl":[],"cors":[],"lifecycle":{},"logging":{},
            "updated":"2026-12-16T03:04:05.1Z","timeCreated":"2025-01-02T03:04:05Z",
            "metageneration":"2","defaultEventBasedHold":false,"versioning":{"enabled":false},
            "billing":{"requesterPays":true},"softDeletePolicy":{"effectiveTime":"2026-01-02T03:04:05.010Z"},
            "iamConfiguration":{"uniformBucketLevelAccess":{"enabled":true},"publicAccessPrevention":"inherited"}
        }"#).unwrap();
        let formatted = bucket(item.clone()).unwrap();
        assert_eq!(formatted.get_str("storage_url"), Some("gs://demo/"));
        assert_eq!(
            formatted.get_str("update_time"),
            Some("2026-12-16T03:04:05+0000")
        );
        assert_eq!(formatted.get_str("default_storage_class"), Some("STANDARD"));
        assert_eq!(formatted.get_i64("metageneration"), Some(2));
        assert_eq!(formatted.get_bool("requester_pays"), Some(true));
        assert_eq!(formatted.get_bool("versioning_enabled"), Some(false));
        assert_eq!(
            formatted.get_bool("uniform_bucket_level_access"),
            Some(true)
        );
        assert_eq!(
            formatted
                .get("soft_delete_policy")
                .unwrap()
                .get_str("effectiveTime"),
            Some("2026-01-02T03:04:05.010000+00:00")
        );
        let raw = raw(item).unwrap();
        assert_eq!(
            raw.get("labels").unwrap().get_str("updated"),
            Some("not a timestamp")
        );
        assert_eq!(raw.get_str("metageneration"), Some("2"));
        assert!(buckets(vec![Json::Null], true).is_err());
        assert!(bucket(Json::parse(r#"{"name":"demo","unknown":1}"#).unwrap()).is_none());
    }
}
