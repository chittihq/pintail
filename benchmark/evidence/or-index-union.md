# An OR over two text columns, answered from both side indexes

`WHERE a = (SELECT ...) OR b = (SELECT ...)` is answered by MySQL from an
index on each column. Pintail looked a scan's rows up by one column only, so
the OR read both columns of the whole table. A scan now takes one lookup per
column and reads each segment at the union of the rows they name; the OR
itself still judges those rows.

## Setup

- One 8-vCPU box, 16 GB, MySQL 8.4 beside the server; the server in a
  container with the limit named. Steal was 0.1% or less in every run quoted
  unless it says otherwise.
- An invented schema. `call_log` has 20M rows, about 8.9 GB in MySQL and
  3.7 GB in 188 segments here; `events` and `page_views` 20M, `messages` 8M,
  `accounts` 500k.
- `SELECT id FROM call_log WHERE from_num = (SELECT CONCAT(country_code,
  local_no) FROM accounts WHERE id = ?) OR to_num = (the same)`, prepared,
  about 80 rows an answer.
- rc4 is the released, profile-guided build. dev and the change are plain
  release builds of one tree, so only those two are a clean pair.
- Merges off in the timed runs (`PINTAIL_COMPACTION_INPUT_ROWS=1`).

## Alone, one client

Median, 20 statements, 8 GB:

| | rc4 | dev | change |
|---|---:|---:|---:|
| first after a start, disk cold | 4,804 ms | 884 ms | 1,084 ms |
| after that | 3,075 ms | 761 ms | 6.5 ms |
| with 40 rounds of writes in the memtable | | 851 ms | 31 ms |
| after flushes, segments not looked up before | | 960-1,298 ms | 24-39 ms |

The first statement builds the postings. The first after a restart with new
segments took 2.4 s once, in a run whose host was stealing CPU. The last two
rows of the change come from that run too.

## Beside other statements

Seven shapes in turn, 24 statements of each at 8 clients and 40 at 32, each
arm on its own fresh copy of one directory with the same writes to catch up
on. Shape 3 is the OR (it reads a text column of the row as well), 1 and 4
are single lookups, 2 a lookup joined back, 5 a small grouped join on a text
key, 6 a filtered distinct count. Medians in ms, two runs of each arm.

14 GB:

| Shape | dev, 8 | change, 8 | dev, 32 | change, 32 |
|---|---:|---:|---:|---:|
| 1 | 194, 202 | 77, 66 | 721, 645 | 225, 231 |
| 2 | 2,719, 2,505 | 923, 872 | 6,933, 7,966 | 2,333, 2,999 |
| 3 | 2,386, 2,626 | 356, 324 | 7,284, 9,024 | 859, 1,162 |
| 4 | 436, 324 | 204, 192 | 1,396, 1,104 | 360, 549 |
| 4hot | 576, 595 | 242, 225 | 2,127, 1,663 | 424, 468 |
| 5 | 1,031, 1,024 | 239, 262 | 2,653, 2,494 | 483, 518 |
| 6 | 625, 731 | 290, 260 | 1,729, 1,617 | 532, 566 |
| wall, s | 25.3, 25.0 | 7.6, 7.2 | 41.3, 40.8 | 10.9, 11.2 |

The other shapes gain because shape 3 no longer takes the scan pool.

4 GB, where the cache (512 MB) has no room for the OR beside the mix's own
lookups:

| Shape | dev, 8 | change, 8 | dev, 32 | change, 32 |
|---|---:|---:|---:|---:|
| 1 | 233, 309 | 261, 192 | 816, 831 | 503, 729 |
| 2 | 3,564, 3,374 | 3,552, 3,022 | 9,664, 11,381 | 7,784, 8,109 |
| 3 | 3,450, 3,608 | 4,035, 3,336 | 9,664, 8,137 | 8,195, 6,276 |
| 4 | 766, 472 | 444, 328 | 1,535, 1,471 | 1,203, 1,143 |
| 4hot | 952, 915 | 1,072, 844 | 1,944, 2,110 | 1,395, 1,338 |
| 5 | 1,214, 1,093 | 1,019, 745 | 2,473, 2,193 | 1,351, 1,221 |
| 6 | 1,140, 915 | 1,078, 773 | 1,699, 2,061 | 1,079, 1,284 |

Alone, with one client, the shapes that do not use the change are within the
noise of dev on the same directory.

## Memory

Text postings take eight bytes a row, 319 MB for both columns of 20M rows.
They live in the side-index cache: an eighth of the process's memory, at
least 256 MB. It is bounded on its own and is not part of the query memory
budget (three quarters), so the two together can take seven eighths.

| Container | Cache | The OR on 20M rows |
|---|---:|---|
| 2 GB | 256 MB | does not fit: read as before |
| 4 GB | 512 MB | fits alone (23 ms); beside 200 MB of other lookups, read as before |
| 14 GB | 1.75 GB | fits: up to about 117M rows of two text columns, less what else is in use |

The first version admitted a union whenever its postings fitted an empty
cache. In the 4 GB mix it and the other shapes then evicted each other: some
20,000 postings built in 448 statements against 406, shape 1 at 106-135 ms
against 61, and the OR no faster. A union is now admitted only when it fits
beside the postings other lookups used in the last ten minutes. The same mix
builds 907 and stays there.

A join that hands a scan its text keys asks the same question first: it needs
one column's postings, and without room for them it reads as if it had
offered nothing.

`PINTAIL_SIDE_INDEX_TRACE=1` logs `lookup left out` when there is no room.

## Disk and restarts

No recopy: a directory written by rc4 builds postings from its segments when
the statement first runs, about a second of wall time and six of CPU here.
Segments written afterwards by a flush or a merge carry a postings section
for each column the index was used on, as they already did for one column.
With both columns written that way `call_log` grew from 3,700 to 4,253 MB,
about 14 bytes a row and column. Loading them after a restart takes about as
long as building them (1.1 s; 4.5 s of CPU against 6).

rc4 starts on the resulting directory and answers as MySQL does.

## Replication

The first use of the OR makes both columns ones that flushes and merges write
postings for. Under a flow of changes over the whole table, with the memtable
cut to 1 MB so that merges rewrite it, 30 s of writes left the mirror this
far behind when they ended (identical copies):

| | dev | change, postings grouped in a tree | change, postings sorted |
|---|---:|---:|---:|
| catching up, s | 0.05, 0.4, 2.2, 2.3 | 9.9, 11.7 | 4.8, 6.3 |

Encoding a segment's text column went from 25 ms to 10 ms per 100,000 mostly
distinct values, with the same bytes written. The rest is the price of the
section on a table being rewritten whole. With the default memtable the two
could not be told apart: 9.0 and 30.5 s with the tree, 12.4 and 15.3 s
for dev.
