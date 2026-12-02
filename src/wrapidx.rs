//! The soft-wrap visual-row table: where each buffer row begins in visual rows.
//!
//! A Fenwick tree over the per-row segment counts, so the two questions a frame asks - the
//! visual row a buffer row starts at, and the buffer row a visual row falls in - are O(log rows),
//! and an edit to one row moves one entry instead of re-summing every row below it.

/// The rows one edit rewrote: `old` rows at `at` became `new` rows there. Every row after them is
/// the row it was, moved, which is why a split or a join need not measure the file again.
///
/// A wrong one of these is a wrong table, not a slow one: the rows it does not name are taken as
/// measured. So an edit that cannot say which rows it rewrote passes none and gets a full rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WrapEdit {
    /// First row the edit rewrote.
    pub(crate) at: usize,
    /// How many rows were there before it.
    pub(crate) old: usize,
    /// How many are there now.
    pub(crate) new: usize,
}

impl WrapEdit {
    /// One row's text changed, and no row came or went.
    pub(crate) fn row(at: usize) -> Self {
        Self { at, old: 1, new: 1 }
    }

    /// Row `at` became two rows: Enter, or a paste that held a newline.
    pub(crate) fn split(at: usize) -> Self {
        Self { at, old: 1, new: 2 }
    }

    /// Rows `at` and `at + 1` became one.
    pub(crate) fn join(at: usize) -> Self {
        Self { at, old: 2, new: 1 }
    }

    /// `gone` rows at `at` went. The row that followed them is measured again, because a delete
    /// that removed a row can carry on into it.
    pub(crate) fn removed(at: usize, gone: usize) -> Self {
        Self {
            at,
            old: gone + 1,
            new: 1,
        }
    }
}

/// One entry per buffer row plus the leading zero: `at(r)` is the visual row buffer row `r`
/// begins at, and it is strictly increasing because every row spans at least one visual row.
///
/// Empty means not built, which is how "wrap is off" and "no frame has run yet" read alike.
#[derive(Debug, Clone, Default)]
pub struct WrapPrefix {
    /// Fenwick sums: `tree[i]` covers rows `i - lowbit(i) .. i`, so `tree[0]` is the unused
    /// leading zero and the table for `n` rows is `n + 1` long.
    tree: Vec<usize>,
}

impl WrapPrefix {
    /// Entries, which is the rows it covers plus one; 0 when it is not built.
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tree.is_empty()
    }

    /// The visual row buffer row `r` begins at; None past the end of the table.
    pub fn at(&self, r: usize) -> Option<usize> {
        (r < self.tree.len()).then(|| self.sum(r))
    }

    /// Visual rows in all; 0 when the table is not built.
    pub fn total(&self) -> usize {
        self.at(self.rows()).unwrap_or(0)
    }

    /// The buffer row visual row `v` falls in: the last row that starts at or before `v`.
    pub fn find(&self, v: usize) -> usize {
        let rows = self.rows();
        if rows == 0 {
            return 0;
        }
        // Each step adds the block of rows the next entry covers, so the walk settles on the
        // largest `r` whose first visual row is at or before `v`.
        let mut step = 1usize << (usize::BITS - 1 - rows.leading_zeros());
        let mut r = 0;
        let mut acc: usize = 0;
        while step > 0 {
            let next = r + step;
            if next <= rows {
                let upto = acc.saturating_add(self.tree[next]);
                if upto <= v {
                    acc = upto;
                    r = next;
                }
            }
            step >>= 1;
        }
        r
    }

    /// Start over from one segment count per row, in one pass.
    ///
    /// This is also the door for a change of row count: inserting in the middle of a Fenwick
    /// tree shifts every index after it, so a row that was split or joined is applied by
    /// rebuilding from counts the caller already holds, not by moving entries.
    pub fn rebuild<I: IntoIterator<Item = usize>>(&mut self, segs: I) {
        self.tree.clear();
        self.tree.push(0);
        self.tree.extend(segs);
        // Each entry starts as its own row; the walk folds it into the entry that covers it,
        // which is the whole build without a sum per row.
        let n = self.tree.len();
        for i in 1..n {
            let j = i + (i & i.wrapping_neg());
            if j < n {
                let v = self.tree[i];
                self.tree[j] += v;
            }
        }
    }

    /// Drop every entry, keeping the allocation for the next build.
    pub fn clear(&mut self) {
        self.tree.clear();
    }

    /// Add a row at the end.
    pub fn push(&mut self, segs: usize) {
        if self.tree.is_empty() {
            self.tree.push(0);
        }
        let i = self.tree.len();
        self.tree.push(0);
        // Only `tree[i]` can be missing the rows below it: a later entry is what covers them.
        let low = i & i.wrapping_neg();
        let mut sum = segs;
        let mut j = i - 1;
        while j > i - low {
            sum += self.tree[j];
            j -= j & j.wrapping_neg();
        }
        self.tree[i] = sum;
    }

    /// Keep the table for the first `rows` rows. A table for zero rows still has its leading
    /// zero, which is not the same state as one that was never built.
    pub fn truncate(&mut self, rows: usize) {
        // The last entry of a Fenwick tree is in no other entry's range, so dropping rows
        // from the end is one pop each.
        while self.tree.len() > rows + 1 {
            self.tree.pop();
        }
        if self.tree.is_empty() {
            self.tree.push(0);
        }
    }

    /// Replace one row's segment count: the whole point, O(log rows).
    pub fn set(&mut self, r: usize, segs: usize) {
        let old = self.segs(r);
        if old == segs {
            return;
        }
        let mut i = r + 1;
        while i < self.tree.len() {
            if segs > old {
                self.tree[i] += segs - old;
            } else {
                self.tree[i] -= old - segs;
            }
            i += i & i.wrapping_neg();
        }
    }

    /// Rows the table covers; 0 when it is not built.
    fn rows(&self) -> usize {
        self.tree.len().saturating_sub(1)
    }

    /// Row `r`'s own segment count, which is what a point update has to know.
    fn segs(&self, r: usize) -> usize {
        self.at(r + 1)
            .unwrap_or(0)
            .saturating_sub(self.at(r).unwrap_or(0))
    }

    /// The sum of the first `r` rows. Must not be called past the end.
    fn sum(&self, r: usize) -> usize {
        let mut acc = 0;
        let mut i = r;
        while i > 0 {
            acc += self.tree[i];
            i -= i & i.wrapping_neg();
        }
        acc
    }

    /// Every entry, for a test that compares against a table summed by hand.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Vec<usize> {
        (0..self.tree.len()).filter_map(|r| self.at(r)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table this replaced: one `usize` per row plus the zero, summed left to right, and
    /// re-summed from an edited row down. The reference, not the implementation.
    #[derive(Debug, Default, Clone)]
    struct ByHand {
        segs: Vec<usize>,
        prefix: Vec<usize>,
    }

    impl ByHand {
        fn of(segs: Vec<usize>) -> Self {
            let mut b = Self {
                segs,
                prefix: vec![0],
            };
            b.resum(0);
            b
        }

        fn resum(&mut self, row: usize) {
            for i in row..self.segs.len() {
                let next = self.prefix[i] + self.segs[i];
                match self.prefix.get_mut(i + 1) {
                    Some(slot) => *slot = next,
                    None => self.prefix.push(next),
                }
            }
            self.prefix.truncate(self.segs.len() + 1);
        }

        fn push(&mut self, segs: usize) {
            self.segs.push(segs);
            self.resum(self.segs.len() - 1);
        }

        fn set(&mut self, r: usize, segs: usize) {
            self.segs[r] = segs;
            self.resum(r);
        }

        fn truncate(&mut self, rows: usize) {
            self.segs.truncate(rows);
            self.prefix.truncate(rows + 1);
        }

        /// The largest row starting at or above `v`, which is what `binary_search` gave.
        fn find(&self, v: usize) -> usize {
            self.prefix.partition_point(|&p| p <= v).saturating_sub(1)
        }
    }

    /// 1..=6, because a segment count below one would break the increase the search relies on.
    fn a_segs() -> impl proptest::prelude::Strategy<Value = usize> {
        1usize..=6
    }

    /// Every question a reader asks, asked of both: the sum at a row, the total, the length,
    /// and the row every visual row falls in.
    fn agree(tree: &WrapPrefix, hand: &ByHand, case: &str) {
        assert_eq!(tree.len(), hand.prefix.len(), "{case}: length");
        assert_eq!(tree.snapshot(), hand.prefix, "{case}: every entry");
        assert_eq!(tree.at(hand.segs.len()), Some(hand.prefix[hand.segs.len()]));
        assert_eq!(
            tree.at(hand.segs.len() + 1),
            None,
            "{case}: one past the end"
        );
        assert_eq!(tree.total(), hand.prefix[hand.segs.len()], "{case}: total");
        let total = tree.total();
        for v in 0..=total + 1 {
            let want = hand.find(v);
            let got = tree.find(v.min(total));
            assert_eq!(got, want, "{case}: visual row {v} of {total}");
            assert_eq!(
                tree.at(got),
                Some(hand.prefix[got]),
                "{case}: the row visual row {v} starts at"
            );
        }
    }

    /// The tree against the table it replaced, under random sequences of the four things that
    /// change it, compared after every one.
    #[test]
    fn the_tree_answers_what_a_summed_table_answers() {
        use proptest::prelude::*;
        use proptest::test_runner::{Config as Runner, TestRunner};

        #[derive(Debug, Clone)]
        enum Op {
            Push(usize),
            Set(usize, usize),
            Truncate(usize),
            Rebuild(Vec<usize>),
        }

        let strategy = prop::collection::vec(
            prop_oneof![
                a_segs().prop_map(Op::Push),
                (0..40usize, a_segs()).prop_map(|(r, s)| Op::Set(r, s)),
                (0..40usize).prop_map(Op::Truncate),
                prop::collection::vec(1usize..=6, 0..40).prop_map(Op::Rebuild),
            ],
            1..40,
        );
        let mut runner = TestRunner::new(Runner::default());
        runner
            .run(&strategy, |steps| {
                let mut tree = WrapPrefix::default();
                let mut hand = ByHand::of(vec![1, 2, 1, 3]);
                tree.rebuild(hand.segs.iter().copied());
                for (i, op) in steps.iter().enumerate() {
                    match op {
                        Op::Push(segs) => {
                            tree.push(*segs);
                            hand.push(*segs);
                        }
                        Op::Set(r, segs) => {
                            if !hand.segs.is_empty() {
                                let r = r % hand.segs.len();
                                tree.set(r, *segs);
                                hand.set(r, *segs);
                            }
                        }
                        Op::Truncate(rows) => {
                            let rows = rows % (hand.segs.len() + 1);
                            tree.truncate(rows);
                            hand.truncate(rows);
                        }
                        Op::Rebuild(segs) => {
                            tree.rebuild(segs.iter().copied());
                            hand = ByHand::of(segs.clone());
                        }
                    }
                    agree(&tree, &hand, &format!("step {i}: {op:?}"));
                }
                Ok(())
            })
            .expect("the tree must answer what the summed table answered");
    }

    /// A point update is not allowed to move any other row: the whole claim of the change.
    #[test]
    fn one_row_set_leaves_every_other_entry_where_it_was() {
        let mut tree = WrapPrefix::default();
        tree.rebuild([3, 1, 2, 4, 1]);
        let before = tree.snapshot();
        assert_eq!(before, vec![0, 3, 4, 6, 10, 11]);
        tree.set(2, 5);
        let after = tree.snapshot();
        assert_eq!(after[..3], before[..3], "the rows above it");
        assert_eq!(after[3..], [9, 13, 14], "itself and the two below");
        assert_eq!(tree.total(), 14);
        assert_eq!(tree.find(5), 2, "the visual row its last segment is on");
        assert_eq!(tree.find(9), 3, "the first visual row of the row below");
    }

    #[test]
    fn an_empty_table_answers_nothing_and_does_not_panic() {
        let tree = WrapPrefix::default();
        assert!(tree.is_empty());
        assert_eq!(tree.len(), 0);
        assert_eq!(tree.at(0), None);
        assert_eq!(tree.total(), 0);
        assert_eq!(tree.find(7), 0);
        assert_eq!(tree.snapshot(), Vec::<usize>::new());
    }

    #[test]
    fn a_table_of_one_empty_row_has_two_entries() {
        let mut tree = WrapPrefix::default();
        tree.rebuild([1]);
        assert_eq!(tree.len(), 2);
        assert_eq!(tree.snapshot(), vec![0, 1]);
        assert_eq!(tree.find(0), 0);
        assert_eq!(tree.total(), 1);
    }
}
