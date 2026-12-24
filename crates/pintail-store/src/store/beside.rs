//! What lies beside each of many key ranges, told without comparing each of
//! them with all the others: a table can hold tens of thousands of segments,
//! and every scan of it asks.

use std::{cmp::Reverse, collections::BinaryHeap};

/// A range of keys, both ends in it, and what ranks it among others.
pub(super) struct Span<K, R> {
    pub(super) low: K,
    pub(super) high: K,
    pub(super) rank: R,
}

/// For each of `spans` the least rank of the others that share a key with it;
/// `None` where none does.
pub(super) fn least_beside<K: Ord, R: Ord + Copy>(spans: &[Span<K, R>]) -> Vec<Option<R>> {
    let mut by_low = (0..spans.len()).collect::<Vec<_>>();
    by_low.sort_by(|left, right| spans[*left].low.cmp(&spans[*right].low));
    let ranks = Least::of(by_low.iter().map(|index| spans[*index].rank));
    let mut least = vec![None; spans.len()];
    // Those that begin before the one looked at, the least rank on top. One
    // that ended before it ends before all that follow as well.
    let mut open = BinaryHeap::new();
    for (place, index) in by_low.iter().enumerate() {
        let span = &spans[*index];
        while open
            .peek()
            .is_some_and(|Reverse((_, other)): &Reverse<(R, usize)>| spans[*other].high < span.low)
        {
            open.pop();
        }
        let before = open.peek().map(|Reverse((rank, _))| *rank);
        // Those that begin inside it are next to it.
        let inside = by_low.partition_point(|other| spans[*other].low <= span.high);
        let behind = ranks.within(place + 1, inside);
        least[*index] = [before, behind].into_iter().flatten().min();
        open.push(Reverse((span.rank, *index)));
    }
    least
}

/// The least of any run of ranks: a binary tree over them, each node the
/// least of the two under it, the ranks themselves in the second half.
struct Least<R>(Vec<Option<R>>);

impl<R: Ord + Copy> Least<R> {
    fn of(ranks: impl ExactSizeIterator<Item = R>) -> Self {
        let count = ranks.len();
        let mut nodes = vec![None; count];
        nodes.extend(ranks.map(Some));
        for node in (1..count).rev() {
            nodes[node] = [nodes[2 * node], nodes[2 * node + 1]]
                .into_iter()
                .flatten()
                .min();
        }
        Self(nodes)
    }

    /// Of the ranks from `start` up to `end`.
    fn within(&self, start: usize, end: usize) -> Option<R> {
        let count = self.0.len() / 2;
        let (mut start, mut end) = (start + count, end + count);
        let mut least = None;
        let mut take = |node: usize| {
            least = [least, self.0[node]].into_iter().flatten().min();
        };
        while start < end {
            if start % 2 == 1 {
                take(start);
                start += 1;
            }
            if end % 2 == 1 {
                end -= 1;
                take(end);
            }
            start /= 2;
            end /= 2;
        }
        least
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_beside_each_is_what_a_look_at_every_pair_finds() {
        let mut state = 11_u64;
        let mut below = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let (mut some, mut none) = (0, 0);
        for round in 0..3_000 {
            let keys = 1 + below(60);
            let spans = (0..below(24))
                .map(|index| {
                    let low = below(keys);
                    let long = [1, 4, 40][usize::try_from(round % 3).unwrap()];
                    Span {
                        low,
                        high: low + below(long),
                        rank: (below(5), index),
                    }
                })
                .collect::<Vec<_>>();
            let every_pair = spans
                .iter()
                .enumerate()
                .map(|(index, span)| {
                    let others = spans.iter().enumerate().filter(|(other, beside)| {
                        *other != index && beside.low <= span.high && beside.high >= span.low
                    });
                    others.map(|(_, beside)| beside.rank).min()
                })
                .collect::<Vec<_>>();
            assert_eq!(least_beside(&spans), every_pair);
            some += every_pair.iter().flatten().count();
            none += every_pair.iter().filter(|rank| rank.is_none()).count();
        }
        assert!(some > 1_000 && none > 1_000, "{some} and {none}");
    }
}
