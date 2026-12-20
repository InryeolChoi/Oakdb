//! Every page of a tree, in chunks shared between trees (issue #139,
//! design 0041).
//!
//! The commit thread clones the tree once a batch (design 0021). A plain
//! `Vec<Arc<Page>>` made that clone copy one pointer and bump one count
//! per page of the file: 1.5 ms a batch for 1 GiB, more than the sync on a
//! fast disk (benchmark 0020). Here the pages are cut into chunks of
//! [`CHUNK`], each behind its own [`Arc`]: a clone copies one pointer per
//! chunk, and changing a page copies only its chunk, the first time a tree
//! changes anything in it, as well as the page itself.

use std::sync::Arc;

use crate::page::Page;

/// Pages per chunk, as a power of two.
const CHUNK_SHIFT: u32 = 8;
/// Pages per chunk.
const CHUNK: usize = 1 << CHUNK_SHIFT;

/// A list of pages, numbered from 0, that clones in O(len / [`CHUNK`]).
#[derive(Clone, Default)]
pub(crate) struct Pages {
    chunks: Vec<Arc<Vec<Arc<Page>>>>,
    len: usize,
}

impl Pages {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Page `i`. Panics if there is none, as indexing a `Vec` does.
    pub(crate) fn get(&self, i: usize) -> &Page {
        let (chunk, at) = self.locate(i);
        &self.chunks[chunk][at]
    }

    /// Adds `page` at the end.
    pub(crate) fn push(&mut self, page: Page) {
        if self.len.is_multiple_of(CHUNK) {
            self.chunks.push(Arc::new(Vec::with_capacity(CHUNK)));
        }
        let last = self.chunks.last_mut().expect("a chunk with room");
        Arc::make_mut(last).push(Arc::new(page));
        self.len += 1;
    }

    /// Puts `page` in place of page `i`. A clone that shares the old page
    /// keeps it.
    pub(crate) fn set(&mut self, i: usize, page: Page) {
        *self.slot(i) = Arc::new(page);
    }

    /// Page `i` to change, its chunk and the page copied first if a clone
    /// shares them.
    pub(crate) fn get_mut(&mut self, i: usize) -> &mut Page {
        Arc::make_mut(self.slot(i))
    }

    /// Where page `i` is kept, in a chunk no clone shares.
    fn slot(&mut self, i: usize) -> &mut Arc<Page> {
        let (chunk, at) = self.locate(i);
        &mut Arc::make_mut(&mut self.chunks[chunk])[at]
    }

    /// The chunk page `i` is in and its place there. Checks `i` against
    /// the length, not the chunks: the last chunk has room past it.
    fn locate(&self, i: usize) -> (usize, usize) {
        assert!(i < self.len, "page {i} of {}", self.len);
        (i >> CHUNK_SHIFT, i & (CHUNK - 1))
    }
}

impl FromIterator<Page> for Pages {
    fn from_iter<I: IntoIterator<Item = Page>>(pages: I) -> Self {
        let mut all = Pages::default();
        for page in pages {
            all.push(page);
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page told apart by `n`: a free page whose next is `n + 1` (0
    /// would read back as none).
    fn page(n: u64) -> Page {
        Page::free(Some(n + 1))
    }

    /// The `n` of [`page`].
    fn next(pages: &Pages, i: usize) -> Option<u64> {
        pages.get(i).next().map(|n| n - 1)
    }

    fn numbered(len: usize) -> Pages {
        (0..len as u64).map(page).collect()
    }

    #[test]
    fn pages_are_kept_in_order_across_chunks() {
        for len in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK + 5] {
            let pages = numbered(len);
            assert_eq!(pages.len(), len);
            for i in 0..len {
                assert_eq!(next(&pages, i), Some(i as u64), "len {len}, page {i}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "page 256 of 256")]
    fn a_page_past_the_end_panics() {
        numbered(CHUNK).get(CHUNK);
    }

    #[test]
    fn set_and_get_mut_change_one_page() {
        let mut pages = numbered(2 * CHUNK + 3);
        pages.set(CHUNK, page(1000));
        *pages.get_mut(2 * CHUNK + 2) = page(2000);
        for i in 0..pages.len() {
            let want = match i {
                i if i == CHUNK => 1000,
                i if i == 2 * CHUNK + 2 => 2000,
                i => i as u64,
            };
            assert_eq!(next(&pages, i), Some(want), "page {i}");
        }
    }

    #[test]
    fn a_clone_shares_every_chunk_until_one_is_changed() {
        let pages = numbered(3 * CHUNK);
        let mut changed = pages.clone();
        assert!((0..3).all(|c| Arc::ptr_eq(&pages.chunks[c], &changed.chunks[c])));

        *changed.get_mut(CHUNK + 7) = page(99);

        // Only the chunk that holds the page was copied, and in it only the
        // page itself: its neighbours are still the same pages.
        assert!(Arc::ptr_eq(&pages.chunks[0], &changed.chunks[0]));
        assert!(!Arc::ptr_eq(&pages.chunks[1], &changed.chunks[1]));
        assert!(Arc::ptr_eq(&pages.chunks[2], &changed.chunks[2]));
        assert!(Arc::ptr_eq(&pages.chunks[1][6], &changed.chunks[1][6]));
        // The clone it came from still has the old page.
        assert_eq!(next(&pages, CHUNK + 7), Some(CHUNK as u64 + 7));
        assert_eq!(next(&changed, CHUNK + 7), Some(99));
    }

    #[test]
    fn a_second_change_in_a_chunk_copies_nothing_more() {
        let pages = numbered(CHUNK);
        let mut changed = pages.clone();
        *changed.get_mut(1) = page(10);
        let copied = Arc::as_ptr(&changed.chunks[0]);
        *changed.get_mut(2) = page(20);
        changed.set(3, page(30));
        assert_eq!(Arc::as_ptr(&changed.chunks[0]), copied);
    }

    #[test]
    fn pushing_onto_a_clone_leaves_the_original_as_it_was() {
        let pages = numbered(CHUNK + 1);
        let mut longer = pages.clone();
        longer.push(page(500));
        longer.push(page(501));
        assert_eq!(pages.len(), CHUNK + 1);
        assert_eq!(longer.len(), CHUNK + 3);
        assert_eq!(next(&longer, CHUNK + 2), Some(501));
        // A full last chunk is pushed onto by starting a new one, which a
        // clone never shares.
        let full = numbered(CHUNK);
        let mut grown = full.clone();
        grown.push(page(7));
        assert_eq!(full.chunks.len(), 1);
        assert_eq!(grown.chunks.len(), 2);
    }
}
