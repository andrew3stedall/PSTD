# Phrase and language plan · proposed analyser v2

Text inside quotes is data, including operators and wildcards. Server-side
analysis applies identically to REST and MCP. Reject empty clauses and
incompatible flags. Return the resolved mode, language, expansions and version.
Never relax a clause on zero hits.

| Body clause | Meaning |
|---|---|
| {"phrase":"terms and conditions"} | Adjacent in order, case-insensitive, punctuation-sensitive, whitespace collapsed |
| {"ordered":{"text":"terms conditions","max_extra_words":1}} | In order, punctuation separates words, one extra word across the whole span |
| {"all":["terms","conditions"]} | Both surface words in any order |
| {"broad":{"text":"approve payments","language":"en","lemma":true}} | All groups, any order, alternatives within each group |

## Standardisation

1. Preserve decoded source text and extraction version. Join only validated,
   contiguous, de-overlapped chunks within one field and source. Never cross
   missing sections, attachments, subject/body boundaries or MIME alternatives.
   Text extraction determines reading order.
2. Quoted phrase applies NFC, full Unicode default case folding, NFC again,
   collapses whitespace runs to one space and trims. Keep marks, symbols,
   punctuation and accents. For each phrase edge that is a word character
   require a word boundary.
3. Group consecutive Unicode letters, marks and numbers for word positions.
   Ordered requires strictly increasing positions, with total gap equal to
   last minus first plus one minus query word count. Default zero. Reject
   wordless ordered queries. Keep stop words, negation and repeated words.
   Punctuation is a separator in ordered mode. Pin Unicode and whitespace
   tables. Enable language-specific segmentation after native-speaker tests.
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
