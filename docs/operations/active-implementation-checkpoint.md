# Active implementation checkpoint

Issue #639 on `t3/implement-issue-639`, no PR yet. #642 merged and closed
through PR #672. Scope: recover the seven reported Tika text/HTML body forms by
validated structure and pin public-fixture expectations.

The approved Tika fixture reproduces all seven missing forms twice with
`/tmp/pstd-639-repro.sh`. No payload bytes are needed in diagnostics.


The Tika leaf entries have nonzero upper bytes in the eight-byte slot for a
32-bit local NID. Cached and uncached property lookup now match the local NID
and reject aliases. Focused regression failed before the change and passed
after. The public repro recovered all seven forms.

## Next exact change

Update the Tika fixture workflow with exact body hashes, MIME expectations,
and measured archive metrics. Run root validation and open the PR.
