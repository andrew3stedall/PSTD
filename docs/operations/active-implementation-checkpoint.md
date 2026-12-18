# Active implementation

Issue #664, PR #669, branch `t3/complete-664`, implementation through `1053230`
plus the follow-up validation commit. Local Unix service only.
The #663 pack and query format, filter grammar and compiler remain reusable.
The policy publisher must carry deletions through its asserted source watermark.

The focused service integration passed. A 300-user synthetic run returned zero
mixed or unauthorized pages and measured −2.2% refresh p95 regression. Root
Rust, CLI, Python wrapper, container builds and sample inspect/extract/batch/progress
ran successfully. Follow-up adds corruption assertions and repeat cold samples.

## Next exact change

Record the repeated benchmark results in search-index/SERVICE.md, remove this
checkpoint, and finalize PR #669 after its exact head clears GitHub checks.
