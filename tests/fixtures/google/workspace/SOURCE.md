# Workspace API comparison inputs

`methods.json` records the method identifiers, endpoint templates, first listed OAuth scope and revisions for the read-only cases in 022e. The command names follow [Google Workspace CLI 0.22.5](https://github.com/googleworkspace/cli/tree/v0.22.5/crates/google-workspace-cli/src). The parameters are synthetic. No account, query history or OAuth secret was copied.

The API fields come from Google's [public Discovery documents](https://github.com/googleapis/google-api-python-client/tree/main/googleapiclient/discovery_cache/documents). The revision of each document is recorded in the fixture. Model Armor stays external. The Cloud SDK exposes two regional GETs for template metadata, but the [gws command builder](https://github.com/googleworkspace/cli/blob/v0.22.5/crates/google-workspace-cli/src/commands.rs) hides service resources for helper-only services. The installed 0.22.5 CLI rejects both raw template commands with status 3.

The Python comparison script constructs temporary cache files for both CLIs and sends all requests to its loopback service. The Rust tests check each method against a pinned origin, the expected path shape and the request grammar. Run `python3 scripts/google-cli-parity.py --filter gws` after building the release binary.


For the optional full schema comparison, place the public documents in a separate directory named by `<service>.<version>.json` or `<service>_<version>.json`. Run `python3 scripts/google-cli-parity.py --schema-cache /path/to/documents`. This checks each recorded revision and API identity, copies only the selected public schema JSON to a temporary cache, and compares methods, response types, and representative reference expansions in both locales. No account or authentication file is needed.

The `sheets +read` comparison checks the [0.22.5 helper](https://github.com/googleworkspace/cli/blob/v0.22.5/crates/google-workspace-cli/src/helpers/sheets.rs). Its default JSON output is preserved when it receives the standard CSV or table flags.
