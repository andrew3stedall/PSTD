# Pack format `mailpk03`

A generation is a manifest and the packs that it lists. This file gives the exact
bytes of part packs (`mailpk03`), routing packs (`mailrt02`), the state pack (`mailst01`),
and the extra manifest keys.

* Integers are little endian. `u16`, `u32`, `u64` have fixed size.
* `varint` is LEB128: seven bits per byte, low bits first, the top bit means more.
* `zigzag(v)` maps a signed integer to `(v << 1) ^ (v >> 63)`.
* `string` is a varint length and that many bytes. `option` is varint 0 for null, or
  varint length + 1 and the bytes.
* Bit streams fill each byte from its low bit. A value's low bit comes first. *Align*
  means zero bits up to the next whole byte.

## Segments, parts and numbers

A shard (or a deterministic group of consecutive small shards when an export has 8 or more
shards) becomes one segment. A large shard is split by text size into parts, and each part
is one pack that can be searched alone. Messages of a part are numbered from 0 in the
order sent time descending, nulls last, then key. Attachments are numbered in message
order, then by attachment key. Tombstones have the numbers after the last message.

A part has these sources, in this order: subjects of all messages, bodies of all
messages, names of all attachments, texts of all attachments. A missing one is an
empty source. With `D` messages and `A` attachments there are `2D + 2A` sources.

* *Words* are numbered through all sources of the part.
* A source is cut into *windows* of 128 words. The last one can be shorter, and an
  empty source has none. Windows are numbered through all sources.
* A source of n words has n + 1 *slots* for separators: before, between and after its
  words. Slots are numbered through all sources, so word `w` of source `s` follows
  slot `w + s`.

## Container

```text
"mailpk03"                      8 bytes
23 sections                     one after the other, no padding
page table                      u32 CRC-32 per page
footer                          length and CRC-32 are in the manifest
```

Pages are 4096 bytes from the start of the file to the end of the last section. The
last one can be shorter. Readers fetch whole pages and check each one. CRC-32 is the
IEEE one, as in zlib. A reader needs only the 4096 bytes of the page table that hold
the checksums of the pages it reads, and checks them against the footer.

`mailpk02` packs, which have no pair index, are not read. Build such an index again.

Footer:

| Field | Type |
|---|---|
| messages, attachments, tombstones, words, facets, windows | 6 × u32. Words and facets are numbers of distinct terms |
| end of each section in the file | 23 × u64 |
| CRC-32 of each 4096 bytes of the page table | u32 each |
| code books, top-word and pair-word tables | rest, see below |

Sections in file order: Docs, Sources, BigramDir, Bigrams, PairRows, PairLists, Text,
TextDir, Gaps, GapDir, GapNames, Words, WordDir, WordLists, WordMarks, Facets, FacetDir,
FacetLists, Cards, CardDir, Keys, KeyDir, KeyHashes. All offsets in directories are
relative to the section they point to. The sections a phrase needs first come first, so
they usually share one page of the page table.

## Codes

**Rice(k)** of v: `v >> k` zero bits, a one bit, then the low k bits. For n sorted
values below u, `k = floor(log2(max(1, floor(floor(u * 985 / 1024) / n))))`.

**Uniform(n)** of i < n: with `k = floor(log2 n)` and `s = 2^(k+1) - n`, an i below s
takes k bits. Any other is `v = i + s`, written as `v >> 1` in k bits, then `v & 1`.

**Huffman**: canonical, at most 12 bits. Codes are given out by length, then symbol,
and written from their top bit. A book is a u16 number of symbols and then one length
per symbol in four bits, low half first. Length 0 means unused.

**Class** of a count n: n < 8 has class n - 1. Otherwise, with `b = floor(log2 n)`, the
class is `7 + 2(b - 3) + (n >> (b - 1) & 1)`, and the low b - 1 bits of n are its *rest*.

Code books and metadata, in order:

1. Huffman book of word classes.
2. 208 varints: number of words in each class.
3. Huffman book of separator ranks.
4. Seven Huffman books of the word dictionary: shared length, new length, four order-1
   byte-class books (context 0 = start/other/non-ASCII, 1 = ASCII vowel, 2 = ASCII
   consonant, 3 = ASCII digit), and count class.
5. Top-word table: varint count `B <= 32`, followed by `B` entries for the most frequent
   words with more than 64 occurrences: string word, u32 text code number, varint posting
   count, varint offset in `WordLists`, varint length in `WordLists`.
6. Pair-word table: varint count `P <= 512`, then for each pair word in byte order the
   varint number of bytes shared with the word before, a string with the rest, and the
   varint length of its row in `PairRows`.
7. The same seven Huffman books of the facet dictionary.

## Docs and Sources

Docs: varint number of messages without a time. Sent times of the others: the first as
a varint of its zigzag, each further one as a varint of how much it is below the one
before. Then a varint number of attachments per message, and a byte per attachment with
its state (0 INDEXED, 1 ENCRYPTED, 2 FAILED, 3 UNSUPPORTED, 4 PENDING).

Sources: one varint per source. Even values encode a unique source of `v >> 1` words stored
in `Text` and `Gaps`. Odd values encode an alias to an earlier unique source at index
`s - (v >> 1)` (only used for sources of at least 16 words with identical word ids and
relative separators); aliased sources occupy no bytes in `Text`, `TextDir`, `Gaps`, or
`GapDir`, while still owning their own window range in postings.

## Text, TextDir

All words of the part as one bit stream, without alignment. The class of a word is

* `80 + 4b + (n >> (b - 2) & 3)` with `b = floor(log2 n)` and n = max(4, occurrences), if
  the word is in more than 64 windows and in at least `floor(windows / 16)` of them;
* the class of its number of windows otherwise.

Words of a class are numbered from 0 in byte order. A word is written as the Huffman
code of its class and the uniform code of its number among the words of the class.

TextDir has 10 bytes for every 512 words: the u32 byte of the Text section in which the
first word starts, then three u16. The low 15 bits of these are the distance in bits
from the start of that byte to words 128, 256 and 384. Where the block has no such word,
the start of the last 128 that exist is repeated. The top bits, first one lowest, give
the bit in the byte where the block itself starts.

A word's position in its source is its number less that of the source's first word. So
the text doubles as the position list. A phrase is checked with words and separators.

## Gaps, GapDir, GapNames

Separators are normalised: whitespace runs are one space, and there is none at the ends
of a source. The usual separator is one space between words and nothing at the ends.
Only others are stored. GapNames holds their distinct texts as strings, by number of
uses descending, then bytes. The place in this list is the *rank*.

Gaps has an aligned block for every 2048 slots: 8 bits k, 16 bits number of entries, then
for each entry Rice(k) of the slots skipped since the last entry, and the rank. Here k is
the Rice parameter for that number of values below 2048. A rank below 32 is its own symbol. Others have
symbol `27 + b` with `b = floor(log2 rank)`, then the low b bits. GapDir has the u32
offset of each block. A source without words has one slot, which holds all of its text.

## Dictionaries

Words, WordDir and WordLists hold the words and the windows with each word. Facets,
FacetDir and FacetLists hold facets. A facet is a kind byte and a value:

| Kind | Value | Postings |
|---|---|---|
| 0 | byte 1 and smtp_exact, or byte 2 and domain, of a BCC participant | messages |
| 1, 2, 3 | smtp_exact of a FROM, TO, CC participant | messages |
| 4, 5, 6 | domain of a FROM, TO, CC participant | messages |
| 7 | scope_id | messages |
| 8 | case-folded attachment name | attachments |
| 9 | case-folded extension | attachments |

Terms are in byte order in leaves of 128. A leaf starts at a byte with 40 bits: the
offset of its first outside list. Then for each term:

1. Huffman codes of the bytes shared with the term before (0 for the first in a leaf)
   and of the number of new bytes. Symbol 31 means 31 or more. Both codes come first when both
   are below 31. Otherwise each code is followed by its 32-bit excess if it is 31.
2. Huffman codes of the new bytes, selecting the byte book from the class of the preceding
   byte (class 0 at the start of a term).
3. Huffman code of the class of the number of postings.
4. One posting: its uniform code. Otherwise the rest of the count. Up to 64 postings follow as
   Rice codes of the values skipped since the last one.
5. With more than 64 postings: for words, 8 bits class less 80 (0 if the class is below 80)
   and 32 bits number in the class. Then 40 bits length of the list in bytes.

Codes use the number of windows, messages or attachments as the universe. The
directory has for each leaf the u32 offset of the leaf and the u32 end of its separator,
then all separators. A separator is the shortest prefix of the leaf's first term that is
above the last term of the leaf before. The first one is the whole term.

Lists are aligned and follow each other in term order. If the count is at least
`floor(universe / 3)`, the list is a bitmap in u32 words. Otherwise it has blocks of 256
values: for each block a u32 first value and a u32 offset in the list, then each block as
a byte k and Rice(k) codes of the gaps less one.

WordMarks finds a rare word's number in its class. For every 16th leaf it has one u32 for
each used class below 80: the number of words of that class in earlier leaves.

## BigramDir and Bigrams

For the `B <= 32` frequent words listed in the footer top-word table, `BigramDir` stores
`2 * B * B + 1` u32 values (empty when `B == 0`): for each ordered pair `(i, j)` in
row-major order, the posting count and byte offset in `Bigrams`, followed by the end
offset. Each non-empty entry in `Bigrams` stores the standard posting list (dense bitmap
or Rice blocks) of starting windows containing adjacent `(top[i], top[j])` within the same
source, aligned and immediately followed by a plain-space bitset (one bit per window for
dense bitmaps, or one bit per posting for block lists) marking windows where at least one
occurrence has a plain single-space separator between the two words.

## PairRows and PairLists

The *pair words* are the 512 most frequent words with more than 64 occurrences, by
number of occurrences descending, then bytes. So the top words are among them. They are
numbered in byte order, and the footer lists them. The pair index holds, for each two
pair words that are not both top words, the windows in which the first is directly
followed by the second in the same source, whatever the separator. As in `Bigrams`, the
window is that of the first word. Two pair words without such a window have no entry.

`PairRows` has one row for each pair word, in order: varint text code number of the word,
varint offset in `PairLists` of the row's first list, and then an entry for each second
word that follows it, by number: varint second-word number less the number after the
previous entry's (or less 0), varint number of windows `n`. With `n <= 4` the windows
follow as varints: the first, then each less the one before, less one. Otherwise a varint
length in bytes of its list in `PairLists`. Lists of a row follow each other from the
row's offset, in entry order.

`PairLists` holds those lists in the standard posting list form (aligned bitmap or Rice
blocks) with the number of windows as the universe.

## Cards and keys

Cards: for every 64 messages, the u32 raw size and an LZ4 block. CardDir has u32
offsets. A card is strings key, rev and scope, option subject, varint number of FROM
participants and a string for each, varint number of attachments and for each a string
key and an option name.

Keys: all messages and tombstones by key, in groups of 64. KeyDir has the u32 offset of
each group. An entry is the varint number of bytes shared with the key before (0 for the
first of a group), a string with the rest, string rev, varint zigzag of source_seq,
8 bytes content digest and a varint message or tombstone number. The content digest is the
start of SHA-256 over the u64 length of rev, rev, a byte (1 UPSERT, 0 DELETE) and
payload_hash. KeyHashes has a u32 hash per entry,
which only lets a delta skip groups. It is the low half of `hash_long` in
[text.rs](src/text.rs).

## Routing packs

Optional routing packs (`mailrt02`) sit after part packs and before the state pack. Each
covers up to 64 part packs in bucket-transposed 64-bit blocked Bloom filters so checking
one word, facet, or message key against all covered parts takes one verified 4096-byte
page read, and one page of its checksum table.

```text
"mailrt02"                      8 bytes
word filter                     word_buckets × P × u64
facet filter                    facet_buckets × P × u64
key filter                      key_buckets × P × u64
page table                      u32 CRC-32 per 4096-byte page
footer                          4 × u32 (P, word_buckets, facet_buckets, key_buckets), u64 seed,
                                then u32 CRC-32 per 4096 bytes of the page table
```

Bucket `b` of a filter holds the u64 of each of the P parts in slot order. A filter has
`ceil(n / 6)` buckets, where n is the number of distinct items of the part with the most,
or none if n is 0. The items are words, facets (kind byte and value) and message keys, and
`h` is `hash_bytes` of the item in [text.rs](src/text.rs). With `mix(z)` the SplitMix64
finalizer (`z ^= z >> 30; z *= 0xbf58476d1ce4e5b9; z ^= z >> 27; z *= 0x94d049bb133111eb;
z ^= z >> 31`, wrapping):

* the bucket is the top 64 bits of the 128-bit product `mix(h ^ seed) × buckets`;
* in slot s the item sets five bits: with
  `m = mix(h ^ rotate_left(seed, 32) ^ (s + 1) × 0x9e3779b97f4a7c15)`, bits
  `m >> 6i & 63` for i from 0 to 4.

A part may hold the item if all of its bits are set. Parts share most of their words, so the
bits differ by slot and the bucket by seed: an absent word that passes one part's filter by
chance is not more likely to pass the others. The builder uses the number of the group's
first part in the manifest as the seed. `mailrt01` packs, whose parts shared one bucket and
mask, are not read. Build such an index again.

## Pair packs

Optional pair packs (`mailpg01`) sit after the routing packs. `mail-index pairs` adds one for each routing pack,
with the same slots. A pair pack repeats `PairRows` and `PairLists` of its parts, arranged by pair, so that
two reads tell which of the parts can hold a phrase of pair words. It only rules parts out.

```text
"mailpg01"                      8 bytes
blocks                          one after the other, no padding
directory                       (W * W + 1) × u32
page table                      u32 CRC-32 per 4096-byte page
footer                          see below
```

The footer has the magic again, the u64 offsets of the start and the end of the directory, a varint number of
slots and the u32 number of windows of each part (0 without a part), a varint number of words `W`, for each word in byte
order a string and two u64 masks, and then the u32 CRC-32 of each 4096 bytes of the page table. The masks
have a bit for each slot in which the word is a pair word, and a top word.

Entry `a * W + b` of the directory is the offset in the file of the block of words `a` and `b`, which ends at the next
entry. A block has an entry for each slot, in order, whose `PairRows` has the pair: varint slot, varint number of windows `n`,
and then with `n <= 4` the windows as in `PairRows`, otherwise a varint length and the list as in `PairLists`.

A pair that is missing from the block does not occur in a slot if both words are pair words there and not both are top words.
Otherwise the pack does not tell. Readers may skip long blocks. `build` with a parent and `compact` leave pair packs out, so
run `pairs` again after them.

## State pack

The last pack of a manifest starts with `mailst01`. It holds the suppressed messages and
the replaced tombstones of parts: for each part that has any, their numbers in order as
varints of the numbers skipped since the last one. So a delta leaves older packs alone.

## Extra manifest keys

`analyzer` also has `normal` and `words`. In `packs`, part packs come first (each with
`part`), followed by zero or more routing packs (each with `routing`), zero or more pair packs
(each with `pairs`), and finally the state pack (none of these keys).

Part pack keys (`part`):

| Key | Meaning |
|---|---|
| segment | Parts with the same number form a segment |
| messages, tombstones | Numbers in the pack, suppressed ones included |
| weight | Estimate of the memory to rewrite the part |
| newest, oldest | Sent time of the first and last message, null if it has none |
| footer | `bytes` and `crc32` of the footer |
| dead | If some are suppressed: `messages` and `tombstones` among them, and `at`, `bytes`, `crc32` of the list in the state pack |

Routing pack keys (`routing`):

| Key | Meaning |
|---|---|
| parts | Array of `P <= 64` part indices in `manifest.packs` (or `null` for slots whose part was removed by compaction) |
| footer | `bytes` and `crc32` of the routing pack footer |

Pair pack keys (`pairs`) are the same as those of a routing pack.

The manifest's digest covers every footer checksum, which covers the page table and
through it every page. So each read is checked without hashing a whole pack.
