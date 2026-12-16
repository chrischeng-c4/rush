# GKE test resources

The input kustomization and resources come from [faberline/core at 39a463a](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/k8s/overlays/gke-test).
[MIT license](LICENSE) also covers the storage-object logic and CLI test cases adapted from that revision.
Both kustomize 5.8.3 and kubectl v1.36.6-dispatcher (Kustomize 5.8.1) emitted the bytes in `expected.yaml` on macOS.
