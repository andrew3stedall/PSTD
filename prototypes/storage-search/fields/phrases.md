# Phrase and language plan · proposed analyser v2

Text inside quotes is data, including operators and wildcards. Server-side
analysis applies identically to REST and MCP. Reject empty clauses and
incompatible flags. Return the resolved mode, language, expansions and version.
Never relax a clause on zero hits.

| Body clause | Meaning |
|---|---|
| {"phrase":"terms and conditions"} | Adjacent in order, case-insensitive, punctuation-sensitive, whitespace collapsed |
| {"literal":"Terms & Conditions"} | Contiguous decoded substring preserving case, marks, punctuation and spacing, including partial words |
| {"ordered":{"text":"terms conditions","max_extra_words":1}} | In order, punctuation separates words, one extra word across the whole span |
| {"all":["terms","conditions"]} | Both surface words in any order |
| {"broad":{"text":"approve payments","language":"en","lemma":true}} | All groups, any order, alternatives within each group |

## Standardisation

1. Preserve decoded source text and extraction version. Join only validated,
   contiguous, de-overlapped chunks within one field and source. Never cross
   missing sections, attachments, subject/body boundaries or MIME alternatives.
   Text extraction determines reading order. Literal cannot recover lost layout.
2. Quoted phrase applies NFC, full Unicode default case folding, NFC again,
   collapses whitespace runs to one space and trims. Keep marks, symbols,
   punctuation and accents. For each phrase edge that is a word character
   require a word boundary. Use literal for case-sensitive codes.
3. Group consecutive Unicode letters, marks and numbers for word positions.
   Ordered requires strictly increasing positions, with total gap equal to
   last minus first plus one minus query word count. Default zero. Reject
   wordless ordered queries. Keep stop words, negation and repeated words.
   Punctuation is a separator in ordered mode. Pin Unicode and whitespace
   tables. For languages requiring segmentation use literal substrings until
   language-specific breakers pass native-speaker tests.
4. Keep address identities, domain rules, dates, exact basenames and identifiers
   outside linguistic expansion. Preserve original offsets or retokenise from
   safe checkpoints. Case folding may change length.
5. Retain every stop word in the index. Skip common candidate anchors only
   when verified later. An optional broad stop list can suppress explicit
   function words, never negation. Disable for short or all-stop-word queries.
   Report suppressed words.
6. Begin broad search with a versioned English inflection dictionary over
   indexed surface forms. Always include the original. Union alternatives per
   term, then intersect groups. Only expand compatible language sources.
   Disclose surface-only fallback for mixed or uncertain language. Curate
   ambiguous forms. No default stemming, accent stripping, compatibility
   folding or synonyms. Test optional broad variants separately.

## Serving

Reuse positional postings in @INDEX_ACTIVE, anchored on the rarest guaranteed
whole word. Intersect offset-adjusted positions per source. Verify normalised
source spans for quotes including surrounding symbols, even across page edges.
Read compressed blocks starting at 64 KiB with checkpoints every 128 words.
Allow for safe Unicode boundaries, including combining marks and split words.
Never rely on a preview to establish absence. Literal substrings such as cat
in bobcat and wordless phrases such as ++ require a complete eligible-source
scan unless an alternative index guarantees recall. Apply permissions and
structured filters first. Queue expensive scans or return an explicit budget
error. Never silently truncate candidate sets, counts or expansions.
Revalidate visibility before returning matches, highlights and counts.

Record Unicode, segmentation, language policy, stop list, lemma dictionary
hash, extraction version and analyser ID in the manifest and audit. Refuse
incompatible readers. Tokenisation or position changes require a new generation.
Query-only dictionaries can be released separately with pinned cursors.

## Pilot

1. Freeze phrase_cases.py examples and add mixed scripts, addresses and codes.
   The Python fixture uses an illustrative three-form lexicon only.
2. Implement source checkpoints, highlights, exact and ordered modes, then
   literal scans and English expansion. Use one schema for MCP and REST.
3. Replay at least 500 queries over 1M stratified messages against exhaustive
   search. Require ordered result and offset parity, zero leaks. Measure p50,
   p95, p99, bytes and credits at 10/50/100 concurrent requests. Include common
   words with rare adjacency, negatives, split words, deleted and hidden files.
   Repeat at 45M before claiming production latency.
4. Retain selective p95 targets of 100 ms subject, 150 ms body and 200 ms
   attachment text. Report common and scan-only searches separately. Add
   high-use adjacent pairs only after measuring. Always verify final matches.

## Sizing supplement to estimate.html

The earlier 627 GB estimate already budgets 67.5B word positions including
stop words. Six bytes per word at 3:1 compression adds 135 GB for a staged
verification copy. Eight bytes per 128 words gives 4.22 GB before source
rounding. Allow 8 GB total for checkpoints and source pointers plus 2 GB
for dictionaries. Total extra 145 GB per generation. With two generations
the planning estimate is 1.545 TB, about A$62/month at A$40/decimal TB.
Exclude optional substring and common-pair indexes, source tables, temporary
storage and compute. Measure against the pilot. The staged copy is optional
if the source can serve equivalent reads fast enough. The original calculator
does not include this supplement.
