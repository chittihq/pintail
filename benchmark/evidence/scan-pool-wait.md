# Selective statements wait for the scan pool, round by round

A statement that decodes a few milliseconds' worth of rows can take many
seconds beside heavy scans. Its time goes to waiting for the scan pool that
every statement shares, once per round. Two changes were built and measured:
skipping key blocks that hold none of a join's keys, and reading a selective
scan in one long round. The first makes the statement cheap alone and does
not help it under load. The second helps it and slows other statements. Neither
is in the engine.

The same pool explains why this shape is slower than in 0.1.8-rc4 beside one
other shape while that shape is faster: see "Against 0.1.8-rc4".

## Setup

- An 8-vCPU box, 16 GB; the server in a container with a 4 GB limit.
- An invented schema: `events`, `call_log` and `page_views` of 24M rows each,
  `messages` of 10M, `accounts` of 500k, mirrored from MySQL 8.4.
- A closed loop of 1, 8 or 32 clients taking seven statement shapes in turn,
  40 statements of each shape per run, `max_execution_time` 30 s.
- Background merges off (`PINTAIL_COMPACTION_INPUT_ROWS=1`) in every arm.
  No pair was run with merges on.
- Shape 2 is the selective one: about 25 ids from a derived table filtered on
  an indexed column, joined back to the same 24M-row table by primary key.
  Shape 1 counts the same derived rows. Shapes 3 to 6 are an OR over two text
  columns, a top-20 of wide rows (4, and 4hot for a frequent key), a grouped
  join and a filtered distinct count.

## Where the time goes

A build with a timer around each trip to the pool, 40 shape 2 statements in
the seven-shape mix:

| Clients | Scan | Rounds a statement | To the first slice | To the round's end | Decode work |
|---:|---|---:|---:|---:|---:|
| 1 | derived table | 8 | 0.1 ms | 2.6 ms | 11.0 ms |
| 1 | join back | 8 | 0.1 ms | 1.3 ms | 3.1 ms |
| 32 | derived table | 8 | 713 ms | 1,363 ms | 32.4 ms |
| 32 | join back | 8 | 366 ms | 573 ms | 3.3 ms |

Means per round; decode work is summed over the pool's threads. At 32 clients
the sixteen rounds come to about 15.5 s a statement, against a median of
17.7 s for the statement. The timing build includes the block skip.

Shape 1 reads the same derived rows, but its count is folded in rounds of the
execution pool that may run long. Its median in that run was 0.8 s.

## Skipping key blocks

The join gives its probe scan the span of the build's keys and a test per
row. Scattered keys span the whole table, so every key block was decoded to
test it. Blocks whose stored extremes hold none of the keys are now skipped.

Shape 2 median, one client, in the mix: 75 ms before, 28 ms after (24
statements). At 32 clients in the mix, 40 statements, one run each: 15.2 s
and 4 timeouts before, 10.5 s and 2 timeouts after. An earlier pair of 24
statements read 19.1 and 17.9 s with 2 timeouts each. That is not a clear
gain.

The change is not ready to land. It makes `key_lookup_join`'s limited plan
read 13 blocks where the full join it replaces now reads 12, which that
test refuses: the plan choice does not know the full join got cheaper.

## One long round

A scan whose reader named the values it wants goes on past its usual 32
slices, up to eight times as many, while the round has kept at most 16,384
rows, holds at most 4 MiB and has decompressed at most 64 MiB. Both changes
are in the "long" arm. Runs in the order shown.

Eight clients, median in seconds:

| Shape | base 1 | long 2 | long 3 | base 4 |
|---|---:|---:|---:|---:|
| 1 | 0.54 | 1.25 | 0.83 | 0.61 |
| 2 | 5.97 | 2.68 | 1.27 | 5.97 |
| 3 | 10.40 | 22.79 | 14.00 | 10.31 |
| 4 | 2.19 | 2.02 | 1.29 | 1.71 |
| 4hot | 2.42 | 4.92 | 2.82 | 2.02 |
| 5 | 2.74 | 6.32 | 3.97 | 2.80 |
| 6 | 1.62 | 2.44 | 1.62 | 1.49 |
| wall, s | 139 | 232 | 133 | 126 |
| server CPU, s | 971 | 1,657 | 952 | 926 |

Shape 3 also timed out 11 times in run 2. No other statement timed out.

Thirty-two clients, shape 2:

| | base 1 | long 2 | long 3 | base 4 |
|---|---:|---:|---:|---:|
| median, s | 30.3 | 9.7 | 5.5 | 19.0 |
| timeouts of 40 | 22 | 0 | 0 | 5 |
| refused at the concurrency limit | 4 | 4 | 2 | 0 |
| server CPU for all shapes, s | 1,138 | 910 | 639 | 685 |

Peak resident memory was 1.2 GB in every arm at 8 clients. At 32 it was 1.5
and 1.7 GB for the base, 2.0 and 1.8 GB for the long rounds. The high-water
mark of the memory budget was not measured.

### How far to trust these runs

- Base 1 at 32 clients and all of long 2 spent much more CPU on the same
  statements than the other runs. These boxes are known to move between two
  CPU speeds, which would explain it, but the speed was not recorded.
- A container image was pulled on the box during long 2.
- Base timeouts at 32 clients were 4, 5 and 22 of 40 across three runs, so
  22 against 0 overstates the gain.
- Runs 3 and 4 used about the same CPU at 8 clients. In that pair shape 2 is
  4.7 times faster and shapes 1, 3, 4hot and 5 are 36 to 42% slower.

## Against 0.1.8-rc4

The released rc4 binary against `1ef9fc7f` (dev, without the two changes
above). rc4 wrote one snapshot and each arm ran on its own copy of it. rc4
runs a statement when it is prepared, so statements were prepared before the
clock started and only EXECUTE is timed. Shape 4 is left out, since rc4 spends
its time preparing it. Steal is the share of the box's CPU time taken by its
host; runs with more than about 3% are marked or left out.

### Shape 2 alone

| Clients | Arm | median, ms | CPU per statement, ms | Steal |
|---:|---|---:|---:|---:|
| 1 | rc4 | 65, 74 | 436, 484 | under 2% |
| 1 | dev | 64 | 413 | under 1% |
| 8 | rc4 | 426, 455 | 407, 432 | under 1% |
| 8 | dev | 441 | 409 | under 1% |
| 32 | rc4 | 1,062, 930 | 429, 412 | under 1% |
| 32 | dev | 1,218 | 409 | under 1% |

A second dev run had heavy steal and is left out. rc4's CPU includes its
PREPARE executions (1, 8 and 32 of them), which were not separated, so its
own cost is somewhat lower than shown. There is no sign that the statement
costs more on dev. Rounds were not counted on rc4; the constants that cut
them are the same.

### Beside the other shapes, 8 clients

Shapes 1, 2, 3, 5 and 6, 24 statements of each, no timeouts. "Without the
sink" is dev with `f7247d73` reverted, the commit that moves a comparison
with a resolved scalar subquery into the scan. Steal 1.2% or less.

| | rc4 | dev | dev without the sink |
|---|---:|---:|---:|
| shape 2 median, s | 0.94, 0.98 | 4.78, 5.09 | 0.83 |
| shape 3 median, s | 9.99, 9.62 | 3.62, 3.41 | 8.24 |
| wall, s | 41.2, 41.4 | 34.4, 32.8 | 33.9 |
| statements a minute | 175, 174 | 209, 220 | 212 |
| CPU per statement, ms | 2,616, 2,546 | 2,186, 2,113 | 2,025 |

With shapes 2 and 3 alone, 40 of each: dev 4.70 and 4.71 s, wall 49.4 s;
without the sink 0.64 and 6.71 s, wall 42.7 s. rc4 had heavy steal there.

So the sink is what makes shape 2 slower: shape 3 is a filter over a whole
24M-row table, finishes two to three times sooner with it, and shape 2 waits
longer for the pool. The finished work is about the same with and without it.

### Beside the other shapes, 32 clients

The same five shapes, 40 statements of each, 4 GB. Each arm was run again
until one run had 2% steal or less; these are those runs.

| Shape | rc4 median, s | timeouts | refused | dev median, s | timeouts | refused |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 0.69 | 0 | 2 | 0.44 | 0 | 0 |
| 2 | 7.94 | 0 | 2 | 16.15 | 0 | 0 |
| 3 | 29.26 | 19 | 0 | 10.04 | 0 | 0 |
| 5 | 6.91 | 0 | 0 | 4.93 | 0 | 3 |
| 6 | 3.07 | 0 | 1 | 2.32 | 0 | 1 |

| | rc4 | dev |
|---|---:|---:|
| wall, s | 67.0 | 45.2 |
| finished of 200 | 176 | 196 |
| finished a minute | 158 | 260 |
| CPU per statement, ms | 2,647 | 1,732 |
| peak resident memory, MB | 3,996 | 1,522 |

Dev is not free of shape 2 timeouts in this mix: two other dev runs with
steal under 3% had 2 and 3 of 40, and one with 13% steal had 15.

Memory differs more than speed. Of six rc4 runs of this condition the kernel
killed two for passing 4 GB. The build without the sink was killed in both
of its runs. None of seven dev runs was. Why the unsunk filter holds so much
more was not looked into.

## A middle way for the sink, not built

The sink could move a comparison into the scan only where the scan can skip
something by it: a key range, a value bound, a side-index lookup, or a text
column whose blocks list their distinct values. The first three can be told
from the comparison and the column types. The last depends on the segments,
which the sink does not see, so the choice would have to be made where the
scan is opened.

From the code, it would not help this case. An OR of two text columns is none
of the four today, so shape 3 would be filtered above the scan again, which
is the arm that ran out of memory. It would also make `col = (SELECT ...)`
behave unlike the same statement with the value written out, which the
optimizer pushes regardless. Answering such an OR through the side index
would take the whole-table scan out of the mix instead.

## Conclusion

A longer round takes the pool for longer and does not add capacity: shape 2
gains what other statements lose. The pool needs to share its threads fairly
between statements, so that a round with little to decode does not wait for
the scans queued before it. Bigger turns are not a substitute, and neither is
making the heavy statement slower.
