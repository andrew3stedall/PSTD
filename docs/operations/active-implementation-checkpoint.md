# Active implementation checkpoint

Issue #665 on `t3/implement-issue-665`. No PR yet. Base `4f6f06c`.

Scope is local REST/MCP over the existing immutable index service. Desktop UI,
ingestion orchestration and Snowflake are outside scope.

The existing Unix-socket service owns policy and query execution. Preserve its
existing protocol while adding an adapter request for generation-pinned pages.

Rust gateway requests and lookahead landed in `a295115`. REST gateway, MCP
adapter, shared schemas and synthetic parity tests are implemented.

Focused acceptance passed (2 Service tests). Root Docker build passed.
Broader Rust and search acceptance results are pending.

## Next exact change

Collect full validation results and remove this checkpoint before opening the PR.
