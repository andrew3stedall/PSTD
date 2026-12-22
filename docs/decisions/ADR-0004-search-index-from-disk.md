# ADR-0004: Serve the 45M search index from disk with large parts and pair packs

## Status

Accepted, 22 December 2026.

## Context

The search index must answer 50 searches/s at peak over 45 million messages, each within one second, on a cheap
Snowflake node. Storage is preferred over memory. The first index made 1,160 to 2,200 disk reads per search, too many for
a small node. Three options were [planned](../operations/search-index-fewer-reads-plan.md) and
[tested](../operations/search-index-45m-disk.md#storage-only-with-fewer-reads-722).

## Decision

Use option C:

- build with `mail-index build --part-text-mib 384`, about 40,000 messages per part;
- add pair packs with `mail-index pairs`;
- serve from a 10,000 IOPS block volume on CPU_X64_S (3 vCPU), with no preload.

## Alternatives

| Option | US dollars a month, business hours | Why not |
|---|---:|---|
| A, larger parts only | 338 | needs a 30,000 IOPS volume at 50 searches/s |
| B, A and a 1.4 GiB preload | 338 | needs a 30,000 IOPS volume at 50 searches/s |
| HIGHMEM_X64_S with 28 GB in memory | 309 | costs more and relies on memory |
| **C** | **208** | |

## Consequences

- Run `pairs` again after a `build` with a parent or a `compact`, which leave pair packs out.
- Pair packs add 16.8 GB to a 195 GB index.
- The volume, about $137 of the $208, is billed even while the node is suspended.
- The 45M test index is in stage `INDEX_LARGE_PARTS`. The previous one, in `INDEX_LARGE`, was removed.

## Revisit when

- Searches of real mail, or network time, bring the slowest search over one second. It was 866 ms in the test.
- A slower volume or automatic suspension is tested.
