# Which segments are merged, and when

Status: rules for the rebuild of the merge planner. The code is judged
against this page.

## Words

- **Base**: a segment with one row per key and no deletes, such that every
  segment sharing keys with it holds only rows newer than its newest row, or as
  new and further on in the manifest, where the later of two counts. A scan
  decodes a base directly.
- **Change**: any other segment: a flush, or what a merge left of flushes.
- **Layer**: segments next to one another in the manifest and side by side in
  key order. One key is in one of them at most, so a merge holds one block of
  a layer open at a time.
- **Small**: at most half of what closes an output, in rows and in bytes.
- **Pile**: more than 64 small segments in one table.

## Rules

1. **An output lies over every base it reaches.** A segment tells its versions
   only as a range. One output of old and new changes that reaches a base newer
   than the old ones makes that base a change. A merge that folds one key range
   therefore closes its outputs outside the range where a base newer than the
   output's oldest row begins. A pile takes only changes newer than every full
   base between the first key of them all and the last, whether or not one of
   them touches it. A merge of neighbours is closed: nothing left out shares
   keys with its inputs. No merge carries a row past one of the same version: a
   plan that would is not run, its output is not published, and the table waits
   before it plans again.
2. **Two occasions, one purpose each.** After a cycle, tables get a merge in
   turn, the longest waiting first, and that merge folds: changes into what
   they lie over, or a few of one size with each other first, as before this
   page. It does the second only once before a fold: not while changes at least
   as large already wait under them. A table that lies deeper than one merge
   may hold open, with more than 2,048 small segments, gives its turn to its
   pile, because a fold weighs each against all. Beside those, one start is
   kept for a pile, and that merge only makes fewer files. It goes to the
   table with the most small files times the starts it has waited for, so the largest pile gets the most of them and every pile
   comes round. It never goes to one whose merge still runs, and does not count
   as the table's turn. But for that deep table neither kind can take the place
   of the other, and nothing is owed.
   No table waits for its merge to close. In the server, which keeps the lock
   of every table it wrote, a merge that still runs when its writer closes goes
   on under that lock, and the next writer takes it over: it leaves the files
   the merge writes alone, starts none beside it, and publishes it once it is
   done. Two tables of a database merge in their turn at a time and one for its
   pile, whichever cycle started them. Whoever removes or replaces a table's
   directory ends its merge first, and so does a stream asked to stop. Without
   the lock a closing writer waits for the merge, as it always did.
   Whichever rule chose it, a merge that takes a base writes bases: nothing it
   leaves out reaches among its keys with rows older than its newest, or as new
   and earlier in the manifest. One of segments of one size that would is passed
   over, and a pair that overlaps is folded with all its cluster, or a key range
   of it. Only a few new rows, a base as well, may go into changes over a larger
   base that stays. Changes merged with each other keep off the bases beside
   them. Earlier builds could take the last base from under a change; reads then
   resolve row by row, and such a table was merged but not folded while many
   flushes came between two turns. It gets a base from its oldest segments in
   its next turns, if as many as hold together fit one merge.
3. **A window folds the oldest changes first**, the lowest keys first among
   those as old, over as many bases as fit the row budget. Only the changes
   that reach the window count against it, with what has to be read for their
   ties. A change that reaches no base does not decide where to fold, and what
   lies outside the cluster does not either.
4. **A pile** is merged as neighbours in key order when more than 64 are
   closed, otherwise as the oldest consecutive small segments that rule 1
   allows. The largest input is at most half of the merge, so a row is
   written again only into a segment twice as large; or the merge fills five
   eighths of an output, after which neighbours leave that segment alone.
5. **Memory is known, not estimated.** A segment's entry holds two numbers: the
   bytes of its rows decoded, and of its largest block. Whoever writes a
   segment has them. For one written before the process started they are read
   once from the file: from the block headers where values are stored plain,
   from the values where they are a dictionary, runs or decimals. One whose
   rows are many enough to be large with every text empty is not asked. A plan
   asks at most 2,048 segments and stops after 4,096 reads; one not asked yet,
   or that cannot be read, is not small. A table is planned at most twice in a
   cycle, for its turn and for its pile. What a chosen plan holds that was not
   asked is read by the merge's own thread before it writes.
   Merges read side by side there, and a stop is noticed between two
   inputs. Such a merge takes the whole share of rule 6 until it knows them,
   and then gives back what it does not need. If its blocks turn out larger
   than that it ends there, and the next plan is cut: it reads what is still
   not known itself. The numbers live in memory only, beside the length of the
   file. The manifest on disk is what it was, so an older build opens the
   table.
6. **One merge holds at most 256 MB of blocks and the descriptors it may have;
   all together 512 MB.** The share is taken before anything is written. A plan
   above it is first asked for segments with blocks larger than rule 7 allows;
   those are dealt with there. Otherwise it is cut by whole layers of changes,
   never by part of the bases. A fold keeps its bases and its oldest changes,
   as many as fit, when these hold half of the rows to fold; the rest is newer
   than all that is written, and lies over it. Otherwise changes are merged
   with each other, those that write the fewest rows for each layer gone. That
   happens twice at most before a fold: a table with new changes between any
   two merges, or with changes of the same rows, would merge those for ever.
   Where no fold is possible, because older and newer changes over the
   base cannot be told apart by their versions, they are merged all the same.
   Such an output is cut at every full base it has to keep off. Two layers,
   bases and changes, or changes and changes, are always allowed however
   many segments lie side by side in them, and count as 256 MB, so no merge waits until no other runs.
7. **A block of wide rows is small.** Where 16,384 rows would take more than 32
   MB, a block holds 8 MB of rows; with a row wider than that, the row and at
   most 8 MB beside it. Older builds read and rewrite such
   segments; the format has always named the block size. Segments
   an older build wrote have larger blocks, 256 MB with rows of 16 KB, and no
   order of merges folds a table of them while every merge is cut around them.
   So a plan that does not fit and has some of more than 64 MB merges nothing:
   each of those is written again on its own, up to 1 GB of files in one turn,
   the way a segment is brought to a newer format. Rows, versions and places
   stay what they were, so it does not matter which are bases and what lies
   over them. It happens once to a segment: a divided one is known by its
   number of rows a block, also where a single row fills it. It holds one
   decoded block, 256 MB with rows of 16 KB and 1.6 GB with rows of 100 KB, and
   for a moment two to three times that while the block is read, because its
   packed and unpacked bytes are there as well; any merge that reads such a
   block does the same. One table in the process does it at a time, while
   others go on with their merges; two databases that ask at the same instant
   may both start.

## What it costs, measured

- Sizes of 2,048 files of a few kilobytes: 13 to 52 ms a plan. The open had
  just read all of them, so next to nothing came from the disk.
- Sizes of large files, with the page cache dropped: none is read of 24
  segments with 190,000 rows of 20 columns. 60 with 12,000 rows of three
  columns, 4 KB each, take 1,864 reads: 0.3 to 0.5 s in the first plan after
  a start, and 1.8 s on a disk held to 500 reads a second. A plan stops after
  4,096 reads, about 8 s on such a disk.
- The first fold of a large table after a start, page cache dropped: 60
  segments of 190,000 rows, 45 of them in one window. Nothing is applied
  for 152 and 204 s before these rules, in two runs, and for 140 and 192 s with
  them. Reading the sizes of all inputs took 3 and 14 s where planning did it.
- Bytes merges write for each byte flushed, before and with these rules, for
  20 million rows and 1,500 random changes a flush. A turn every 115 cycles:
  27.4 to 27.9, and 22.9. A turn only every 460 cycles: 3.8 to 5.8 with up to
  941 files, and 6.7 with at most 86. The second costs more, and buys the
  number of files.

## Why each step makes progress, and why it ends

- A pile merge leaves fewer files. By rule 4 a row takes part at most once
  for each doubling, and once to finish its segment.
- A window removes every change over its bases. The oldest changes lose their
  lowest keys each time, so windows walk the table and reach every base;
  what is left on either side is one layer per window at most.
- A cut merge turns two or more layers into one, and its blocks obey rule 7,
  so the next holds more layers. After the first rewrite of old wide blocks,
  30 layers fit at once. The changes it leaves merged become the oldest and
  the largest; and every third cut merge at the latest folds, however many
  flushes come between two.
- The whole table is merged only when the changes over a single base outweigh
  the row budget, or when it has fewer than two bases. What has to be read
  with a window for its ties counts as well.
- Turns go round, so a table with changes is folded once per round, however
  many others have piles, unless it is deeper than one merge may hold open
  with more than 2,048 small segments each time. A pile's claim grows with
  every flush and with every start another table gets.
- That has a limit: a very wide table beside hundreds that are as busy. A
  merge of 100 columns holds 79 inputs, one of 400 columns 20. In a simulation
  with random keys, a flush of 20 rows a cycle and tables beside it that all
  have piles, 400 columns beside 230 tables level off at 380 files and 11,000
  rows not folded in 5,000 cycles. With 100 columns beside 460 more files come
  between two turns than all its merges take: 1,900 after 4,000 cycles, and
  39,000 rows not folded, half as many as arrived.
  And with 400 columns beside 230, where every fourth flush holds only new
  keys, hardly anything is folded: such a flush is a base as new as the changes
  around it, a cut fold takes all bases, and what is left out then does not lie
  over all that would be written.

## The findings of the sixth review

| Finding | Answer |
|---|---|
| One row size per table, once too low, then too high (Opus P1-1, agy P2-1) | Rule 5: a size per segment, nothing learned |
| A pair of unequal files is refused once two fill the limit (agy P2-1) | Rules 5 and 6: a small segment is at most half of an output, so four fit |
| A fold never reaches the bases while flushes wait (Opus P2-1) | Rules 6 and 7: the cut is rare, and ends after one rewrite |
| Changes outgrow the budget, the table is rewritten whole (Opus P2-2, agy P2-6) | Rules 1 and 3 |
| All inputs load a block before the limit is checked (Opus P2-3, agy P1-1) | Rule 5: known before the merge starts; no stop half way |
| Debt lost or frozen (agy P2-2) | Rule 2: no debt |
| A cut window makes bases into changes (agy P2-3) | Rules 1 and 6 |
| A running merge takes the kept start (agy P2-4) | Rule 2 |
| A stop halves the open inputs and rewrites bases side by side (agy P2-5) | Rule 6: one cut, by layers, for descriptors too; no stop |
| Outputs of a stopped merge stay (agy P2-7) | Rule 5: no such stop |
