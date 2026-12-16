# Workspace API comparison inputs

`methods.json` records the method identifiers, endpoint templates, first listed OAuth scope and revisions for the read-only cases in 022e. The command names follow [Google Workspace CLI 0.22.5](https://github.com/googleworkspace/cli/tree/v0.22.5/crates/google-workspace/src). The parameters are synthetic. No account, query history or OAuth secret was copied.

The API fields come from Google's [public Discovery documents](https://github.com/googleapis/google-api-python-client/tree/main/googleapiclient/discovery_cache/documents). The revision of each document is recorded in the fixture. Model Armor stays external. The Cloud SDK exposes two regional GETs for template metadata, but the [gws command builder](https://github.com/googleworkspace/cli/blob/v0.22.5/crates/google-workspace-cli/src/commands.rs) hides service resources for helper-only services. The installed 0.22.5 CLI rejects both raw template commands with status 3.

The Python comparison script constructs temporary cache files for both CLIs and sends all requests to its loopback service. The Rust tests check each method against a pinned origin, the expected path shape and the request grammar. Run `python3 scripts/google-cli-parity.py --filter gws` after building the release binary.
