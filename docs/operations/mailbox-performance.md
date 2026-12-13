# Mailbox and embedded EML rendering (#646)

EML, mbox, recursive, MH, separate, KMail, Thunderbird and MSG now group
records by message once per export. MSG reuses the same groups for its EML
companion. The index borrows the original records and preserves source order.
Duplicate keys retain the previous first-match EML and last-match MSG rules.
Attachment integrity checks still hash the bytes. Embedded messages require a
unique child and text body, complete payloads and no nested child.

## Reproduction

Compare release builds with the same Rust toolchain. For the baseline at
`451fbe6`, use the updated benchmark example with the original library.
The example times rendering, status serialization and artifact concatenation.
It excludes PST decoding, fixture setup, and the final SHA-256 calculation.

```sh
cargo build --release --bin pstd --example content_output_benchmark
target/release/examples/content_output_benchmark eml 16000 256
target/release/examples/content_output_benchmark msg 4000 256
rustc --edition=2021 -O tools/synthetic_pst.rs -o /tmp/synthetic-pst
/tmp/synthetic-pst --messages 16000 --seed 7 /tmp/mail.pst
for profile in canonical eml msg; do
  time target/release/pstd extract --input /tmp/mail.pst --output "/tmp/export-$profile" --output-profile "$profile"
done
```

Each synthetic rendering case has one recipient, one 256-byte text body and
one four-byte attachment per message. Three alternating release comparisons
returned identical status and artifact hashes on both builds. Median times
were 75.36 s to 0.369 s for EML and 16.92 s to 0.500 s for MSG. Other builds
and benchmarks were running on this machine. The baseline was particularly
sensitive to machine load, ranging from 43.25 to 86.18 s for EML.

## End-to-end checks

The 16,000-message synthetic PST (seed 7) produced 16,043 extracted messages
including children, 4,798 extracted attachments and 215 unavailable attachments
on each build. The generator deliberately includes damaged inputs. The
comparison hashes each TAR member name followed by its bytes in archive order
under `outputs/`, `bodies/` and `attachments/`. This includes profile status
but excludes per-run IDs, times and other run metadata.

| Profile | Compared entries | SHA-256 on both builds |
|---|---:|---|
| Canonical | 23,711 | `4dad815c2ebbb51c16dfd8c38dbf1dc68401d58f60af857fd5a70fa511f8fcc4` |
| EML | 39,545 | `e661e7d5b800b2e872ff8d1626974841854c0e84e521454e02059b6f64cf03b1` |
| MSG | 55,420 | `b9292374e251b12773d4dae88648059e42dc77ac8545e37661e2e3fea1f0eacf` |

For an automated comparison, keep a copy of the baseline binary and run
`python scripts/benchmark_mailbox.py /tmp/pstd-old target/release/pstd /tmp/mail.pst`.
Allow space for about 1 GiB of temporary output for this fixture.

| Full CLI profile | Baseline | Candidate | Observed ratio |
|---|---:|---:|---:|
| Canonical | 11.50 s | 8.46 s | 1.36× |
| EML | 74.18 s | 11.01 s | 6.74× |
| MSG | 412.97 s | 13.22 s | 31.24× |

Canonical and EML use back-to-back wall times with other work on the
machine. MSG was timed separately under variable load. Earlier concurrent
runs of canonical (30.31 s to 9.26 s) and EML (127.61 s to 11.79 s) show why
a single 10× EML result should not be treated as repeatable. On the small
Tika test PST the median of 20 alternating EML runs changed from 15.81 ms
to 15.21 ms. Most of the gain comes from avoiding repeated scans at scale.
The default profile still spends time parsing and writing canonical evidence.
The separate `pstd-eml` executable was not benchmarked.
