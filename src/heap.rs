//! The heap: blocks per memory type, each carved by a [`TlsfRange`].

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::fmt;

use crate::tlsf::{Region, TlsfRange, next_owner};

/// The thin adapter between the heap and a GPU API: it makes and destroys blocks and nothing else.
///
/// ```
/// use heapr::HeapBackend;
///
/// struct Counting(u32);
/// impl HeapBackend for Counting {
///     type Block = u32;
///     type Err = ();
///     type DedicatedTo = ();
///     fn create_block(&mut self, _: u32, _: u64, _: Option<&()>) -> Result<u32, ()> {
///         self.0 += 1;
///         Ok(self.0)
///     }
///     fn destroy_block(&mut self, _: u32) {}
///     fn mapped_ptr(&self, _: &u32) -> Option<*mut u8> {
///         None
///     }
/// }
///
/// assert_eq!(Counting(0).create_block(0, 64, None), Ok(1));
/// ```
pub trait HeapBackend {
    /// What the backend calls one block, such as a device memory handle.
    type Block;
    /// Why a block could not be made.
    type Err;
    /// The one value a dedicated block needs from its buffer, which the heap passes to
    /// [`create_block`](Self::create_block) untouched and never reads (Vulkan: the `VkBuffer` to
    /// chain in `VkMemoryDedicatedAllocateInfo`).
    type DedicatedTo;

    /// Make a block of `size` bytes in `memory_type`. `dedicated` is `Some` for a block made for
    /// one buffer, and `None` for a shared block.
    ///
    /// # Errors
    ///
    /// The backend's own error. The heap makes no change when it gets one.
    fn create_block(
        &mut self,
        memory_type: u32,
        size: u64,
        dedicated: Option<&Self::DedicatedTo>,
    ) -> Result<Self::Block, Self::Err>;

    /// Destroy a block. The heap calls it on the clean path only: for a block nothing is allocated
    /// from ([`Heap::free`] and [`Heap::trim`]), and for every block, in use or not, in
    /// [`Heap::destroy_all`]. It never calls it when the heap is dropped or [leaked](Heap::leak).
    fn destroy_block(&mut self, block: Self::Block);

    /// Where the block is mapped in host memory, if it is. The heap adds an allocation's offset
    /// to this ([`Heap::mapped_ptr`]).
    fn mapped_ptr(&self, block: &Self::Block) -> Option<*mut u8>;
}

/// The two decisions the heap leaves to the caller. Both take `&self`: a policy that follows a
/// budget reads it from a cell or an atomic that its owner updates.
///
/// ```
/// use heapr::Policy;
///
/// /// Blocks of 64 MiB, and no emptied block is kept.
/// struct Plain;
/// impl Policy for Plain {
///     fn block_size(&self, _memory_type: u32, _open_blocks: usize, _request: u64) -> u64 {
///         64 << 20
///     }
///     fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool {
///         false
///     }
/// }
///
/// assert_eq!(Plain.block_size(0, 0, 1), 64 << 20);
/// ```
pub trait Policy {
    /// The size of the block to open when no open block of `memory_type` holds a request of
    /// `request` bytes; `open_blocks` is how many shared blocks of that type are open.
    ///
    /// The heap opens a block of at least `request` bytes whatever this returns, so a policy may
    /// answer `request` itself to open a block sized to the need, for instance when the memory
    /// that is left is too little for a whole block. A fresh block starts at offset 0, so the
    /// request's alignment needs no room. The policy and the `admit` closure of [`Heap::alloc`]
    /// own any budget: the heap has none.
    fn block_size(&self, memory_type: u32, open_blocks: usize, request: u64) -> u64;

    /// Whether to keep a shared block that has just become empty, rather than destroy it.
    /// `block_size` is the emptied block's size, `open_blocks` the shared blocks open in that type
    /// (this one included) and `empty_bytes` the bytes held by the type's empty blocks (this one
    /// included). Keeping the last block of a type is `open_blocks == 1`. [`Heap::trim`] destroys
    /// what was kept. A dedicated block is always destroyed when its allocation is freed.
    fn retain_empty(
        &self,
        memory_type: u32,
        block_size: u64,
        open_blocks: usize,
        empty_bytes: u64,
    ) -> bool;
}

/// A request to [`Heap::alloc`] or [`Heap::plan`].
///
/// ```
/// use heapr::{HeapBackend, Request};
///
/// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = u32;
/// # fn create_block(&mut self, _: u32, _: u64, _: Option<&u32>) -> Result<(), ()> { Ok(()) }
/// # fn destroy_block(&mut self, _: ()) {}
/// # fn mapped_ptr(&self, _: &()) -> Option<*mut u8> { None } }
/// let shared = Request::<B>::shared(1, 4096, 256);
/// let own = Request::<B>::dedicated(1, 1 << 30, 7);
/// assert!(shared.dedicated.is_none() && own.dedicated == Some(7));
/// ```
pub struct Request<A: HeapBackend> {
    /// Bytes wanted; not `0`.
    pub size: u64,
    /// Alignment of the offset in the block; a power of two. The block's start is taken to be
    /// aligned for any alignment asked, which the backend's memory is for the usual ones.
    pub align: u64,
    /// Which memory type to take it from; the heap keeps its blocks apart by this number.
    pub memory_type: u32,
    /// `Some` asks for a block of the request's own, made with this value; `None` shares one.
    pub dedicated: Option<A::DedicatedTo>,
}

impl<A: HeapBackend> Request<A> {
    /// A request to sit in a shared block.
    #[must_use]
    pub fn shared(memory_type: u32, size: u64, align: u64) -> Self {
        Self {
            size,
            align,
            memory_type,
            dedicated: None,
        }
    }

    /// A request for a block of its own, made with `dedicated` (alignment `1`: the allocation is
    /// at offset 0 of its block).
    #[must_use]
    pub fn dedicated(memory_type: u32, size: u64, dedicated: A::DedicatedTo) -> Self {
        Self {
            size,
            align: 1,
            memory_type,
            dedicated: Some(dedicated),
        }
    }

    fn validate(&self) -> Result<(), BadRequest> {
        if self.size == 0 {
            Err(BadRequest::ZeroSize)
        } else if !self.align.is_power_of_two() {
            Err(BadRequest::BadAlign)
        } else {
            Ok(())
        }
    }
}

impl<A: HeapBackend> fmt::Debug for Request<A>
where
    A::DedicatedTo: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("size", &self.size)
            .field("align", &self.align)
            .field("memory_type", &self.memory_type)
            .field("dedicated", &self.dedicated)
            .finish()
    }
}

/// What [`Heap::alloc`] will do for a request, as [`Heap::plan`] reports it, and what `admit`
/// is asked about.
///
/// ```
/// use heapr::Commit;
///
/// assert_eq!(Commit::InOpenBlock.new_bytes(), 0);
/// assert_eq!(Commit::NewBlock { block_size: 128, request: 20 }.new_bytes(), 128);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// A block of the request's own, of this many bytes.
    Own(u64),
    /// A range in a block that is already open: no memory is asked of the backend.
    InOpenBlock,
    /// A new shared block of `block_size` bytes, of which `request` bytes go to this request.
    NewBlock {
        /// Size of the block to create, as the policy chose it (at least `request`).
        block_size: u64,
        /// Bytes the request asks for.
        request: u64,
    },
}

impl Commit {
    /// The bytes this commit asks the backend for: what a budget check would count.
    #[must_use]
    pub fn new_bytes(&self) -> u64 {
        match *self {
            Self::Own(size) => size,
            Self::InOpenBlock => 0,
            Self::NewBlock { block_size, .. } => block_size,
        }
    }
}

/// Why a request is refused before anything is decided.
///
/// ```
/// use heapr::BadRequest;
///
/// assert_eq!(BadRequest::ZeroSize.to_string(), "a request of zero bytes");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadRequest {
    /// `size` is `0`.
    ZeroSize,
    /// `align` is not a power of two (`0` included).
    BadAlign,
}

impl fmt::Display for BadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroSize => "a request of zero bytes",
            Self::BadAlign => "an alignment that is not a power of two",
        })
    }
}

impl core::error::Error for BadRequest {}

/// Why [`Heap::alloc`] failed: the three causes are kept apart, because the caller reacts to each
/// differently (a refusal by `admit` frees and retries; a backend error may be out of memory).
///
/// ```
/// use heapr::{BadRequest, HeapErr};
///
/// let err: HeapErr<&str, &str> = HeapErr::Refused("over budget");
/// assert_eq!(err.to_string(), "refused: over budget");
/// let err: HeapErr<&str, &str> = HeapErr::Invalid(BadRequest::ZeroSize);
/// assert_eq!(err.to_string(), "bad request: a request of zero bytes");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeapErr<B, E> {
    /// The request itself is malformed.
    Invalid(BadRequest),
    /// `admit` refused the plan; nothing was made.
    Refused(E),
    /// The backend could not make the block; nothing was changed.
    Backend(B),
}

impl<B: fmt::Display, E: fmt::Display> fmt::Display for HeapErr<B, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(e) => write!(f, "bad request: {e}"),
            Self::Refused(e) => write!(f, "refused: {e}"),
            Self::Backend(e) => write!(f, "backend: {e}"),
        }
    }
}

impl<B: fmt::Debug + fmt::Display, E: fmt::Debug + fmt::Display> core::error::Error
    for HeapErr<B, E>
{
}

/// Identifies a block: its memory type, the slot it sits in and the slot's generation. A slot is
/// reused after its block is gone, and the generation tells the new block's id from the old one's.
///
/// ```
/// use heapr::BlockId;
///
/// assert!(BlockId::default() == BlockId::default());
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId {
    memory_type: u32,
    slot: u32,
    generation: u32,
}

impl BlockId {
    /// The index of the block's slot in its memory type; slots are numbered from 0 in the order
    /// they were first needed. See [`Heap`] for which slot a block takes.
    #[must_use]
    pub fn slot(&self) -> usize {
        self.slot as usize
    }
}

/// A live allocation, to be given back to [`Heap::free`]. It is not `Clone`, so it can be freed
/// only once; dropping it without freeing leaves its range in use for good.
///
/// ```
/// # use heapr::*;
/// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = ();
/// # fn create_block(&mut self, _: u32, _: u64, _: Option<&()>) -> Result<(), ()> { Ok(()) }
/// # fn destroy_block(&mut self, _: ()) {}
/// # fn mapped_ptr(&self, _: &()) -> Option<*mut u8> { None } }
/// # struct P; impl Policy for P { fn block_size(&self, _: u32, _: usize, _: u64) -> u64 { 1024 }
/// # fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool { false } }
/// let mut heap = Heap::new(B, P);
/// let a = heap.alloc(&Request::<B>::shared(3, 100, 64), |_| Ok::<(), ()>(())).unwrap();
/// assert_eq!((a.memory_type(), a.size(), a.offset() % 64), (3, 100, 0));
/// ```
#[must_use = "an allocation that is dropped, not freed, keeps its range in use for good"]
#[derive(Debug, PartialEq, Eq)]
pub struct Allocation {
    heap: usize,
    block: BlockId,
    memory_type: u32,
    offset: u64,
    size: u64,
    /// `None` for a dedicated block, where the whole block is the allocation.
    region: Option<Region>,
}

impl Allocation {
    /// The block it lives in.
    #[must_use]
    pub fn block_id(&self) -> BlockId {
        self.block
    }

    /// The memory type it was taken from.
    #[must_use]
    pub fn memory_type(&self) -> u32 {
        self.memory_type
    }

    /// Offset in the block; a multiple of the alignment asked.
    #[must_use]
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Bytes, as asked.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether it has a block of its own.
    #[must_use]
    pub fn is_dedicated(&self) -> bool {
        self.region.is_none()
    }
}

/// What a heap holds, from [`Heap::stats`].
///
/// ```
/// assert_eq!(heapr::HeapStats::default().blocks, 0);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeapStats {
    /// Blocks open, shared and dedicated.
    pub blocks: usize,
    /// Of those, shared blocks that nothing is allocated from (kept by the policy).
    pub empty_blocks: usize,
    /// Bytes of every open block.
    pub block_bytes: u64,
    /// Bytes allocated: the sizes of the live allocations.
    pub used_bytes: u64,
}

struct Shared<B> {
    backing: B,
    range: TlsfRange,
}

struct Own<B> {
    backing: B,
    size: u64,
}

enum Block<B> {
    Shared(Shared<B>),
    Own(Own<B>),
}

/// A place for one block. It outlives its block: a slot is never removed, and `generation` is
/// bumped each time a block is put in it.
struct Slot<B> {
    generation: u32,
    block: Option<Block<B>>,
}

/// The slots of one memory type, and how many of them hold a shared block.
struct TypeSlots<B> {
    slots: Vec<Slot<B>>,
    shared: usize,
}

impl<B> TypeSlots<B> {
    /// Put `block` in `slot`, or in a new slot at the end when `slot` is `None`.
    fn place(&mut self, memory_type: u32, slot: Option<usize>, block: Block<B>) -> BlockId {
        let index = slot.unwrap_or(self.slots.len());
        if index == self.slots.len() {
            self.slots.push(Slot {
                generation: 0,
                block: None,
            });
        }
        let s = &mut self.slots[index];
        debug_assert!(s.block.is_none());
        s.generation = s.generation.wrapping_add(1);
        self.shared += usize::from(matches!(block, Block::Shared(_)));
        s.block = Some(block);
        BlockId {
            memory_type,
            slot: u32::try_from(index).expect("heapr: more than u32::MAX slots"),
            generation: s.generation,
        }
    }

    fn take(&mut self, slot: usize) -> Block<B> {
        let block = self.slots[slot]
            .block
            .take()
            .expect("heapr: the slot was just found full");
        self.shared -= usize::from(matches!(block, Block::Shared(_)));
        block
    }
}

/// Blocks per memory type, carved into ranges by TLSF.
///
/// The slot model is gpu-allocator 0.28's. A memory type has a list of slots that only grows,
/// each empty or holding a block, shared and dedicated alike:
///
/// - a request for a shared range is tried against the shared blocks from the **last slot to the
///   first**, and takes the first that holds it;
/// - a new shared block goes in the **last** empty slot, or after the last slot if none is empty;
/// - a dedicated block goes in the **first** empty slot, or after the last slot if none is empty;
/// - a slot is emptied when its block is destroyed.
///
/// The heap does no locking: the caller owns it behind whatever lock it has, so `admit` runs
/// under that lock, between the plan and what it commits.
///
/// Memory is reused at once when it is freed: the caller frees only what the GPU is done with.
/// There is no destroying `Drop`: [`destroy_all`](Self::destroy_all) is the clean teardown and
/// [`leak`](Self::leak) the explicit way to walk away from blocks that may still be in use.
///
/// An [`Allocation`] belongs to the heap that made it; giving it to another heap panics, as does
/// giving back an allocation whose block is gone.
///
/// See the [crate documentation](crate) for an example.
pub struct Heap<A: HeapBackend, P: Policy> {
    id: usize,
    backend: A,
    policy: P,
    types: BTreeMap<u32, TypeSlots<A::Block>>,
}

impl<A: HeapBackend, P: Policy> Heap<A, P> {
    /// An empty heap; no block is made until a request needs one.
    #[must_use]
    pub fn new(backend: A, policy: P) -> Self {
        Self {
            id: next_owner(),
            backend,
            policy,
            types: BTreeMap::new(),
        }
    }

    /// The backend, to read what it keeps.
    #[must_use]
    pub fn backend(&self) -> &A {
        &self.backend
    }

    /// The policy, to read what it follows.
    #[must_use]
    pub fn policy(&self) -> &P {
        &self.policy
    }

    /// Shared blocks open in `memory_type`, empty ones included, dedicated ones not: the
    /// `open_blocks` the policy sees.
    #[must_use]
    pub fn open_blocks(&self, memory_type: u32) -> usize {
        self.types.get(&memory_type).map_or(0, |t| t.shared)
    }

    /// What [`alloc`](Self::alloc) would commit for this request, changing nothing: the dry run
    /// that lets a budget guard run before the allocation, without a mirror of the heap.
    ///
    /// # Errors
    ///
    /// [`BadRequest`] for a zero size or an alignment that is not a power of two.
    ///
    /// ```
    /// # use heapr::*;
    /// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = ();
    /// # fn create_block(&mut self, _: u32, _: u64, _: Option<&()>) -> Result<(), ()> { Ok(()) }
    /// # fn destroy_block(&mut self, _: ()) {}
    /// # fn mapped_ptr(&self, _: &()) -> Option<*mut u8> { None } }
    /// # struct P; impl Policy for P { fn block_size(&self, _: u32, _: usize, _: u64) -> u64 { 1024 }
    /// # fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool { false } }
    /// let heap = Heap::new(B, P);
    /// assert_eq!(
    ///     heap.plan(&Request::<B>::shared(0, 100, 1)),
    ///     Ok(Commit::NewBlock { block_size: 1024, request: 100 })
    /// );
    /// ```
    pub fn plan(&self, req: &Request<A>) -> Result<Commit, BadRequest> {
        req.validate()?;
        if req.dedicated.is_some() {
            return Ok(Commit::Own(req.size));
        }
        let open = self.types.get(&req.memory_type);
        let fits = open.is_some_and(|t| {
            t.slots.iter().rev().any(|slot| match &slot.block {
                Some(Block::Shared(b)) => b.range.fits(req.size, req.align),
                _ => false,
            })
        });
        if fits {
            return Ok(Commit::InOpenBlock);
        }
        let open_blocks = open.map_or(0, |t| t.shared);
        let block_size = self
            .policy
            .block_size(req.memory_type, open_blocks, req.size)
            .max(req.size);
        Ok(Commit::NewBlock {
            block_size,
            request: req.size,
        })
    }

    /// Commit exactly what [`plan`](Self::plan) says. `admit` runs once, on that plan, before
    /// anything is created; if it returns an error, that error comes back as
    /// [`HeapErr::Refused`] and nothing was made. The slot a block takes is in the
    /// [type's documentation](Heap).
    ///
    /// # Errors
    ///
    /// [`HeapErr::Invalid`] for a bad request, [`HeapErr::Refused`] when `admit` refuses and
    /// [`HeapErr::Backend`] when the backend cannot make the block; the heap is unchanged in each.
    ///
    /// # Panics
    ///
    /// If the heap fails to commit its own plan, which would be a bug in it.
    pub fn alloc<E>(
        &mut self,
        req: &Request<A>,
        admit: impl FnOnce(&Commit) -> Result<(), E>,
    ) -> Result<Allocation, HeapErr<A::Err, E>> {
        let commit = self.plan(req).map_err(HeapErr::Invalid)?;
        admit(&commit).map_err(HeapErr::Refused)?;
        let memory_type = req.memory_type;
        let heap = self.id;
        let made = |block: BlockId, offset: u64, size: u64, region: Option<Region>| Allocation {
            heap,
            block,
            memory_type,
            offset,
            size,
            region,
        };
        match commit {
            Commit::Own(size) => {
                let backing = self
                    .backend
                    .create_block(memory_type, size, req.dedicated.as_ref())
                    .map_err(HeapErr::Backend)?;
                let slots = self.types.entry(memory_type).or_insert_with(TypeSlots::new);
                let first_empty = slots.slots.iter().position(|s| s.block.is_none());
                let block =
                    slots.place(memory_type, first_empty, Block::Own(Own { backing, size }));
                Ok(made(block, 0, size, None))
            }
            Commit::InOpenBlock => {
                let found = self.types.get_mut(&memory_type).and_then(|t| {
                    t.slots.iter_mut().enumerate().rev().find_map(|(i, slot)| {
                        let Some(Block::Shared(b)) = &mut slot.block else {
                            return None;
                        };
                        let region = b.range.alloc(req.size, req.align)?;
                        let block = BlockId {
                            memory_type,
                            slot: i as u32,
                            generation: slot.generation,
                        };
                        Some((block, region))
                    })
                });
                let (block, region) =
                    found.expect("heapr: the plan found a range the commit did not");
                Ok(made(block, region.offset, region.size, Some(region)))
            }
            Commit::NewBlock { block_size, .. } => {
                let backing = self
                    .backend
                    .create_block(memory_type, block_size, None)
                    .map_err(HeapErr::Backend)?;
                let mut range = TlsfRange::new(block_size);
                let region = range
                    .alloc(req.size, req.align)
                    .expect("heapr: a new block holds a request no bigger than itself");
                let slots = self.types.entry(memory_type).or_insert_with(TypeSlots::new);
                let last_empty = slots.slots.iter().rposition(|s| s.block.is_none());
                let block = slots.place(
                    memory_type,
                    last_empty,
                    Block::Shared(Shared { backing, range }),
                );
                Ok(made(block, region.offset, region.size, Some(region)))
            }
        }
    }

    /// Give an allocation back. A dedicated block is destroyed. A shared range is merged with its
    /// free neighbours, and if that empties its block the policy's
    /// [`retain_empty`](Policy::retain_empty) says whether to keep the block.
    ///
    /// The range is reused by the next request at once, so the caller frees only memory the GPU
    /// is done with.
    ///
    /// # Panics
    ///
    /// If the allocation was not made by this heap, or its block is gone.
    pub fn free(&mut self, allocation: Allocation) {
        self.check(&allocation);
        let Allocation {
            block,
            memory_type,
            region,
            ..
        } = allocation;
        let slots = self
            .types
            .get_mut(&memory_type)
            .expect("heapr: checked above");
        let slot = block.slot();
        let Some(region) = region else {
            let Block::Own(own) = slots.take(slot) else {
                unreachable!("heapr: checked above")
            };
            self.backend.destroy_block(own.backing);
            return;
        };
        let Some(Block::Shared(shared)) = &mut slots.slots[slot].block else {
            unreachable!("heapr: checked above")
        };
        shared.range.free(region);
        if shared.range.live() != 0 {
            return;
        }
        let block_size = shared.range.capacity();
        let empty_bytes = slots
            .slots
            .iter()
            .filter_map(|s| match &s.block {
                Some(Block::Shared(b)) if b.range.live() == 0 => Some(b.range.capacity()),
                _ => None,
            })
            .sum();
        if !self
            .policy
            .retain_empty(memory_type, block_size, slots.shared, empty_bytes)
        {
            let Block::Shared(gone) = slots.take(slot) else {
                unreachable!("heapr: checked above")
            };
            self.backend.destroy_block(gone.backing);
        }
    }

    /// Destroy every shared block nothing is allocated from, including the ones the policy
    /// kept, and return the bytes freed.
    pub fn trim(&mut self) -> u64 {
        let mut freed = 0;
        for slots in self.types.values_mut() {
            for slot in 0..slots.slots.len() {
                let Some(Block::Shared(b)) = &slots.slots[slot].block else {
                    continue;
                };
                if b.range.live() == 0 {
                    let Block::Shared(gone) = slots.take(slot) else {
                        unreachable!("heapr: just matched")
                    };
                    freed += gone.range.capacity();
                    self.backend.destroy_block(gone.backing);
                }
            }
        }
        freed
    }

    /// The backend's block an allocation lives in, to bind memory to.
    ///
    /// # Panics
    ///
    /// If the allocation was not made by this heap.
    #[must_use]
    pub fn block(&self, allocation: &Allocation) -> &A::Block {
        self.check(allocation);
        let slots = &self.types[&allocation.memory_type];
        match &slots.slots[allocation.block.slot()].block {
            Some(Block::Shared(b)) => &b.backing,
            Some(Block::Own(b)) => &b.backing,
            None => unreachable!("heapr: checked above"),
        }
    }

    /// Where the allocation is in host memory: the block's mapping moved on by the offset, or
    /// `None` if the block is not mapped.
    ///
    /// # Panics
    ///
    /// If the allocation was not made by this heap.
    #[must_use]
    pub fn mapped_ptr(&self, allocation: &Allocation) -> Option<*mut u8> {
        let base = self.backend.mapped_ptr(self.block(allocation))?;
        Some(base.wrapping_add(usize::try_from(allocation.offset).ok()?))
    }

    /// What the heap holds now.
    #[must_use]
    pub fn stats(&self) -> HeapStats {
        let mut stats = HeapStats::default();
        for block in self
            .types
            .values()
            .flat_map(|t| t.slots.iter())
            .filter_map(|s| s.block.as_ref())
        {
            stats.blocks += 1;
            match block {
                Block::Shared(b) => {
                    stats.empty_blocks += usize::from(b.range.live() == 0);
                    stats.block_bytes += b.range.capacity();
                    stats.used_bytes += b.range.used();
                }
                Block::Own(b) => {
                    stats.block_bytes += b.size;
                    stats.used_bytes += b.size;
                }
            }
        }
        stats
    }

    /// The clean teardown: destroy every block, in use or not, and return the backend. Call it
    /// only once the GPU is done with every allocation.
    pub fn destroy_all(self) -> A {
        let Self {
            mut backend, types, ..
        } = self;
        for slot in types.into_values().flat_map(|t| t.slots) {
            match slot.block {
                Some(Block::Shared(b)) => backend.destroy_block(b.backing),
                Some(Block::Own(b)) => backend.destroy_block(b.backing),
                None => {}
            }
        }
        backend
    }

    /// Walk away from every block without destroying it, and return the backend: the way out
    /// when the device is hung and memory may still be in use, where destroying it is undefined
    /// behaviour. The backend's block values are forgotten, not dropped, so neither
    /// [`destroy_block`](HeapBackend::destroy_block) nor a `Drop` of the block type runs on them;
    /// the heap's own host-side bookkeeping is freed.
    pub fn leak(self) -> A {
        let Self { backend, types, .. } = self;
        for slot in types.into_values().flat_map(|t| t.slots) {
            match slot.block {
                Some(Block::Shared(b)) => core::mem::forget(b.backing),
                Some(Block::Own(b)) => core::mem::forget(b.backing),
                None => {}
            }
        }
        backend
    }

    /// Panic unless `allocation` was made by this heap and its block is the one in its slot.
    fn check(&self, allocation: &Allocation) {
        assert!(
            allocation.heap == self.id,
            "heapr: an allocation of another heap"
        );
        let slot = self
            .types
            .get(&allocation.memory_type)
            .and_then(|t| t.slots.get(allocation.block.slot()))
            .filter(|s| s.generation == allocation.block.generation);
        let matches = slot.is_some_and(|s| {
            matches!(
                (&s.block, allocation.region.is_some()),
                (Some(Block::Shared(_)), true) | (Some(Block::Own(_)), false)
            )
        });
        assert!(matches, "heapr: an allocation whose block is gone");
    }
}

impl<B> TypeSlots<B> {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            shared: 0,
        }
    }
}
