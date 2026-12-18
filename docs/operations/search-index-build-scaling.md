# Search index build scaling

An exploratory run measured how the `mail-index build` worker count related to
wall time on a synthetic one-million-message input. It ran every combination of
2, 4, 6, 8, 10, 12 and 16 workers with memory budgets of 2, 4, 6, 8, 10, 12 and
16 GiB, one build at a time. Each cell ran once.

The table reports mean wall time over the seven memory budgets for each worker
count. Values are seconds.

| Workers | Mean build time (s) |
|---:|---:|
| 2 | 73.230 |
| 4 | 62.775 |
| 6 | 61.177 |
| 8 | 56.478 |
| 10 | 53.790 |
| 12 | 53.550 |
| 16 | 52.451 |

Build time fell as worker count increased, with most of the measured reduction
between 2 and 10 workers. The mean at 16 workers was 28.4% lower than at 2; moving
from 10 to 16 workers improved the mean by a further 2.5%. For this input and
machine, the results suggest diminishing returns above 10 workers.

These are single runs, not repeated medians. The memory budget also varied
between runs, and cache state or background load may affect individual timings.
Treat the averages as directional evidence for this synthetic workload, not as
a general worker recommendation. `--memory-mb` is the builder's working-memory
budget; it is not a cap on total process RSS.
