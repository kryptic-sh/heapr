//! The two-level segregated fit (TLSF) range allocator: it hands out offset ranges inside one
//! block of memory it never touches.

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{
    AtomicUsize,
    Ordering,
};

/// Second-level index width: each power-of-two size range is split into `2^SLI` classes, so a
/// size class is at most `1/2^SLI` (about 3%) wide.
const SLI: u32 = 5;
/// Classes per power-of-two range.
const SL: usize = 1 << SLI;
static NEXT_OWNER: AtomicUsize = AtomicUsize::new(0);

/// A number no other call of this function has returned, for the life of the process: it tells
/// one range, or one heap, from another.
pub(crate) fn next_owner() -> usize {
    let owner = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
    assert!(owner != usize::MAX, "heapr: the owner counter ran out");
    owner
}

/// "No node": the end of a list or of the physical chain.
const NIL: u32 = u32::MAX;

/// A live range handed out by [`TlsfRange::alloc`].
///
/// It is a handle as well as a range: [`TlsfRange::free`] finds the range's node from it in O(1)
/// and refuses a handle that is stale or from another range, so a double free or a foreign free
/// is a loud panic rather than a corrupt free list. It can only be made by [`TlsfRange::alloc`].
///
/// ```
/// use heapr::TlsfRange;
///
/// let mut range = TlsfRange::new(1024);
/// let region = range.alloc(100, 16).unwrap();
/// assert_eq!((region.offset, region.size), (0, 100));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// First byte of the range, from the start of the block; a multiple of the alignment asked.
    pub offset: u64,
    /// Length of the range: exactly the size asked, with no rounding.
    pub size: u64,
    node: u32,
    gen_: u32,
    owner: usize,
}

/// What a [`TlsfRange`] holds right now, from [`TlsfRange::stats`].
///
/// ```
/// use heapr::TlsfRange;
///
/// let mut range = TlsfRange::new(1000);
/// let _ = range.alloc(100, 1).unwrap();
/// let stats = range.stats();
/// assert_eq!((stats.used, stats.free, stats.free_ranges, stats.largest_free), (100, 900, 1, 900));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeStats {
    /// Size of the block this range manages.
    pub capacity: u64,
    /// Sum of the sizes of the live regions.
    pub used: u64,
    /// Bytes not in a live region: `capacity - used`.
    pub free: u64,
    /// Number of live regions.
    pub live: usize,
    /// Number of maximal free ranges: free neighbours are always merged.
    pub free_ranges: usize,
    /// Size of the biggest free range; the biggest request with no alignment that fits.
    pub largest_free: u64,
}

#[derive(Debug, Clone)]
struct Node {
    offset: u64,
    size: u64,
    /// The node at the lower offset, in block order (not list order).
    prev_phys: u32,
    next_phys: u32,
    /// Links in the free list of the node's class; meaningful only while `free`.
    prev_free: u32,
    next_free: u32,
    free: bool,
    /// Bumped on every state change of the slot, so a stale [`Region`] never matches.
    gen_: u32,
}

/// A TLSF sub-allocator over the offsets `0..capacity` of one block.
///
/// Free ranges sit in lists by size class, found through two levels of bitmaps, so a typical
/// [`alloc`](Self::alloc) and every [`free`](Self::free) is O(1). Ranges are split exactly (no
/// size is rounded up in what is handed out) and free neighbours are merged on `free`, so freeing
/// everything leaves one range.
///
/// An alignment is met by over-reserving: a free range that holds the size plus the alignment
/// less one always fits, whatever its offset, and the unused head and tail go back to the free
/// lists. Only if no such range exists does [`alloc`](Self::alloc) look at the lists that could
/// still hold the request by luck of the offset, so it fails only when no free range can hold the
/// size at its aligned offset.
///
/// ```
/// use heapr::TlsfRange;
///
/// let mut range = TlsfRange::new(4096);
/// let a = range.alloc(100, 1).unwrap();
/// let b = range.alloc(100, 256).unwrap();
/// assert_eq!(b.offset % 256, 0);
/// range.free(a);
/// range.free(b);
/// assert_eq!(range.stats().free_ranges, 1);
/// ```
#[derive(Debug)]
pub struct TlsfRange {
    owner: usize,
    capacity: u64,
    nodes: Vec<Node>,
    /// Slots of `nodes` no longer in the block chain, ready for reuse.
    spare: Vec<u32>,
    /// Head of the free list of each class.
    heads: Vec<u32>,
    /// One bit per class: its list is not empty.
    bitmap: Vec<u64>,
    /// One bit per word of `bitmap`: the word is not zero.
    summary: u64,
    free_bytes: u64,
    free_ranges: usize,
    live: usize,
}

/// The class a free range of `size` bytes is listed in.
fn class_of(size: u64) -> usize {
    if size < SL as u64 {
        return size as usize;
    }
    let lg = 63 - size.leading_zeros();
    let shift = lg - SLI;
    let sl = (size >> shift) as usize - SL;
    (lg - SLI + 1) as usize * SL + sl
}

/// The first class whose every range holds at least `size` bytes, or `None` if no `u64` size
/// does.
fn class_up(size: u64) -> Option<usize> {
    if size < SL as u64 {
        return Some(size as usize);
    }
    let shift = 63 - size.leading_zeros() - SLI;
    let rounded = size.checked_add((1u64 << shift) - 1)?;
    Some(class_of(rounded))
}

impl TlsfRange {
    /// A range with the whole of `0..capacity` free.
    ///
    /// ```
    /// use heapr::TlsfRange;
    ///
    /// let range = TlsfRange::new(1 << 20);
    /// assert_eq!(range.stats().largest_free, 1 << 20);
    /// ```
    #[must_use]
    pub fn new(capacity: u64) -> Self {
        let classes = class_of(capacity) + 1;
        let mut range = Self {
            owner: next_owner(),
            capacity,
            nodes: Vec::new(),
            spare: Vec::new(),
            heads: vec![NIL; classes],
            bitmap: vec![0; classes.div_ceil(64)],
            summary: 0,
            free_bytes: 0,
            free_ranges: 0,
            live: 0,
        };
        if capacity > 0 {
            let first = range.new_node(0, capacity);
            range.insert_free(first);
        }
        range
    }

    /// Reserve `size` bytes at an offset that is a multiple of `align`, or `None` if no free range
    /// can hold them.
    ///
    /// The range chosen is the first one the lists give, not the tightest: a request is served
    /// from the smallest class guaranteed to fit it. Before giving up, the lists between that
    /// class and the request's own are searched range by range, which is what makes `None` mean
    /// that no free range holds `size` bytes at its aligned offset. That search is O(free ranges
    /// in those lists) and runs only where the call would otherwise fail.
    ///
    /// # Panics
    ///
    /// If `size` is `0` or `align` is not a power of two. [`Heap`](crate::Heap) refuses such a
    /// request with an error before it gets here.
    ///
    /// ```
    /// use heapr::TlsfRange;
    ///
    /// let mut range = TlsfRange::new(100);
    /// assert!(range.alloc(60, 1).is_some());
    /// assert!(range.alloc(60, 1).is_none());
    /// ```
    #[must_use]
    pub fn alloc(&mut self, size: u64, align: u64) -> Option<Region> {
        let found = self.find(size, align)?;
        self.remove_free(found);
        let (offset, node_size) = (
            self.nodes[found as usize].offset,
            self.nodes[found as usize].size,
        );
        let pad = offset.wrapping_neg() & (align - 1);
        let tail = node_size - pad - size;

        // The head keeps the found node (it stays a free range of `pad` bytes) and the used
        // range is split off after it; with no pad the found node is the used range itself.
        let used = if pad > 0 {
            let used = self.split_after(found, pad);
            self.nodes[found as usize].free = true;
            self.insert_free(found);
            used
        } else {
            found
        };
        if tail > 0 {
            let rest = self.split_after(used, size);
            self.insert_free(rest);
        }
        let node = &mut self.nodes[used as usize];
        node.free = false;
        node.gen_ = node.gen_.wrapping_add(1);
        self.live += 1;
        Some(Region {
            offset: offset + pad,
            size,
            node: used,
            gen_: node.gen_,
            owner: self.owner,
        })
    }

    /// Whether [`alloc`](Self::alloc) with these arguments would succeed, without changing
    /// anything. It runs the same search, so it cannot disagree.
    ///
    /// ```
    /// use heapr::TlsfRange;
    ///
    /// let range = TlsfRange::new(100);
    /// assert!(range.fits(100, 1));
    /// assert!(!range.fits(101, 1));
    /// ```
    ///
    /// # Panics
    ///
    /// As [`alloc`](Self::alloc).
    #[must_use]
    pub fn fits(&self, size: u64, align: u64) -> bool {
        self.find(size, align).is_some()
    }

    /// Give a region back, merging it with a free neighbour on either side.
    ///
    /// A region may be freed once. The caller frees only memory nothing is using any more: the
    /// range is handed out again at once.
    ///
    /// # Panics
    ///
    /// If `region` is not live in this range: freed already, or made by another range.
    ///
    /// ```
    /// use heapr::TlsfRange;
    ///
    /// let mut range = TlsfRange::new(100);
    /// let region = range.alloc(100, 1).unwrap();
    /// range.free(region);
    /// assert_eq!(range.stats().used, 0);
    /// ```
    pub fn free(&mut self, region: Region) {
        assert!(
            region.owner == self.owner,
            "heapr: freed a region of another range: {region:?}"
        );
        let idx = region.node;
        let live = self.nodes.get(idx as usize).is_some_and(|n| {
            !n.free && n.gen_ == region.gen_ && n.offset == region.offset && n.size == region.size
        });
        assert!(
            live,
            "heapr: freed a region that is not live in this range: {region:?}"
        );
        self.live -= 1;
        let node = &mut self.nodes[idx as usize];
        node.free = true;
        node.gen_ = node.gen_.wrapping_add(1);

        let mut idx = idx;
        let next = self.nodes[idx as usize].next_phys;
        if next != NIL && self.nodes[next as usize].free {
            self.remove_free(next);
            self.absorb_next(idx);
        }
        let prev = self.nodes[idx as usize].prev_phys;
        if prev != NIL && self.nodes[prev as usize].free {
            self.remove_free(prev);
            self.absorb_next(prev);
            idx = prev;
        }
        self.insert_free(idx);
    }

    /// The size of the block the range manages, in O(1).
    ///
    /// ```
    /// assert_eq!(heapr::TlsfRange::new(64).capacity(), 64);
    /// ```
    #[must_use]
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Bytes in live regions, in O(1).
    ///
    /// ```
    /// assert_eq!(heapr::TlsfRange::new(64).used(), 0);
    /// ```
    #[must_use]
    pub fn used(&self) -> u64 {
        self.capacity - self.free_bytes
    }

    /// Number of live regions, in O(1).
    ///
    /// ```
    /// assert_eq!(heapr::TlsfRange::new(64).live(), 0);
    /// ```
    #[must_use]
    pub fn live(&self) -> usize {
        self.live
    }

    /// What the range holds now; unlike the accessors above, it finds the largest free range,
    /// which walks one free list.
    ///
    /// ```
    /// use heapr::TlsfRange;
    ///
    /// assert_eq!(TlsfRange::new(64).stats().free_ranges, 1);
    /// ```
    #[must_use]
    pub fn stats(&self) -> RangeStats {
        RangeStats {
            capacity: self.capacity,
            used: self.used(),
            free: self.free_bytes,
            live: self.live,
            free_ranges: self.free_ranges,
            largest_free: self.largest_free(),
        }
    }

    /// The free range `alloc` would use, if any.
    fn find(&self, size: u64, align: u64) -> Option<u32> {
        assert!(size > 0, "heapr: a zero-size request");
        assert!(
            align.is_power_of_two(),
            "heapr: an alignment that is not a power of two"
        );
        // Worst case, the free range starts one byte past an aligned offset.
        let need = size.saturating_add(align - 1);

        // Every range in a class from `class_up(need)` on holds `need` bytes, so it fits
        // whatever its offset.
        if let Some(class) = class_up(need).and_then(|c| self.next_class(c)) {
            return Some(self.heads[class]);
        }

        // Nothing guaranteed to fit. A range of at least `size` bytes can still fit by luck of
        // its offset, and those are in the lists from the request's own class up to the class of
        // `need`; look at each one's ranges.
        let last = class_of(need);
        let mut from = class_of(size);
        while let Some(class) = self.next_class(from) {
            if class > last {
                break;
            }
            let mut cursor = self.heads[class];
            while cursor != NIL {
                let node = &self.nodes[cursor as usize];
                let pad = node.offset.wrapping_neg() & (align - 1);
                if pad
                    .checked_add(size)
                    .is_some_and(|total| total <= node.size)
                {
                    return Some(cursor);
                }
                cursor = node.next_free;
            }
            from = class + 1;
        }
        None
    }

    /// The first class at or after `from` whose list is not empty.
    fn next_class(&self, from: usize) -> Option<usize> {
        let word = from / 64;
        let masked = self.bitmap.get(word)? & (!0u64 << (from % 64));
        if masked != 0 {
            return Some(word * 64 + masked.trailing_zeros() as usize);
        }
        // Words past `word`; `checked_shl` covers `word` being the last of 64 words, where there
        // is nothing above it.
        let above = self.summary & (!0u64).checked_shl(word as u32 + 1).unwrap_or(0);
        if above == 0 {
            return None;
        }
        let word = above.trailing_zeros() as usize;
        Some(word * 64 + self.bitmap[word].trailing_zeros() as usize)
    }

    fn largest_free(&self) -> u64 {
        if self.summary == 0 {
            return 0;
        }
        let word = 63 - self.summary.leading_zeros() as usize;
        let class = word * 64 + 63 - self.bitmap[word].leading_zeros() as usize;
        let mut best = 0;
        let mut cursor = self.heads[class];
        while cursor != NIL {
            best = best.max(self.nodes[cursor as usize].size);
            cursor = self.nodes[cursor as usize].next_free;
        }
        best
    }

    fn new_node(&mut self, offset: u64, size: u64) -> u32 {
        let node = Node {
            offset,
            size,
            prev_phys: NIL,
            next_phys: NIL,
            prev_free: NIL,
            next_free: NIL,
            free: true,
            gen_: 0,
        };
        if let Some(idx) = self.spare.pop() {
            let gen_ = self.nodes[idx as usize].gen_;
            self.nodes[idx as usize] = Node { gen_, ..node };
            idx
        } else {
            self.nodes.push(node);
            u32::try_from(self.nodes.len() - 1)
                .ok()
                .filter(|&idx| idx != NIL)
                .expect("heapr: no more than u32::MAX - 1 ranges fit in a block")
        }
    }

    /// Cut node `idx` (not in a free list) after its first `first` bytes, returning the new node
    /// for the rest, which is not in a free list either.
    fn split_after(&mut self, idx: u32, first: u64) -> u32 {
        let (offset, size, next) = {
            let n = &self.nodes[idx as usize];
            (n.offset, n.size, n.next_phys)
        };
        let rest = self.new_node(offset + first, size - first);
        self.nodes[rest as usize].prev_phys = idx;
        self.nodes[rest as usize].next_phys = next;
        if next != NIL {
            self.nodes[next as usize].prev_phys = rest;
        }
        self.nodes[idx as usize].size = first;
        self.nodes[idx as usize].next_phys = rest;
        rest
    }

    /// Merge the node after `idx` into it and drop that node. Neither is in a free list.
    fn absorb_next(&mut self, idx: u32) {
        let next = self.nodes[idx as usize].next_phys;
        let (size, after) = {
            let n = &self.nodes[next as usize];
            (n.size, n.next_phys)
        };
        self.nodes[idx as usize].size += size;
        self.nodes[idx as usize].next_phys = after;
        if after != NIL {
            self.nodes[after as usize].prev_phys = idx;
        }
        let gone = &mut self.nodes[next as usize];
        gone.free = false;
        gone.gen_ = gone.gen_.wrapping_add(1);
        self.spare.push(next);
    }

    fn insert_free(&mut self, idx: u32) {
        let class = class_of(self.nodes[idx as usize].size);
        let head = self.heads[class];
        let node = &mut self.nodes[idx as usize];
        node.free = true;
        node.prev_free = NIL;
        node.next_free = head;
        self.free_bytes += node.size;
        if head != NIL {
            self.nodes[head as usize].prev_free = idx;
        }
        self.heads[class] = idx;
        self.bitmap[class / 64] |= 1 << (class % 64);
        self.summary |= 1 << (class / 64);
        self.free_ranges += 1;
    }

    fn remove_free(&mut self, idx: u32) {
        let node = &self.nodes[idx as usize];
        let (class, prev, next, size) = (
            class_of(node.size),
            node.prev_free,
            node.next_free,
            node.size,
        );
        if prev != NIL {
            self.nodes[prev as usize].next_free = next;
        } else {
            self.heads[class] = next;
        }
        if next != NIL {
            self.nodes[next as usize].prev_free = prev;
        }
        if self.heads[class] == NIL {
            self.bitmap[class / 64] &= !(1 << (class % 64));
            if self.bitmap[class / 64] == 0 {
                self.summary &= !(1 << (class / 64));
            }
        }
        self.free_bytes -= size;
        self.free_ranges -= 1;
    }
}

#[cfg(test)]
mod tests;
