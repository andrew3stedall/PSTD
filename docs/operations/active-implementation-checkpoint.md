# Active implementation checkpoint

Issue #665 on `t3/implement-issue-665`. No PR yet. Base `4f6f06c`.

Scope is local REST/MCP over the existing immutable index service. Desktop UI,
ingestion orchestration and Snowflake are outside scope.

The existing Unix-socket service owns policy and query execution. Preserve its
existing protocol while adding an adapter request for generation-pinned pages.

Rust gateway requests and page lookahead implemented. Compilation pending.

## Next exact change

Implement the loopback REST gateway, stdio MCP client adapter, schemas and tests.
