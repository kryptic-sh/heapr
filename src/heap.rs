//! The heap: blocks per memory type, each carved by a [`TlsfRange`].

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::fmt;

use crate::tlsf::{
    Region,
    TlsfRange,
    next_owner,
};

/// What a block is for, as [`HeapBackend::create_block`] is told.
///
/// ```
/// use heapr::BlockKind;
///
/// let kind = BlockKind::Dedicated(&7u32);
/// assert_eq!(kind, BlockKind::Dedicated(&7));
/// assert_ne!(kind, BlockKind::Personal);
/// ```
#[derive(Debug, PartialEq, Eq)]
pub enum BlockKind<'a, D> {
    /// A block that many allocations share.
    Shared,
    /// A block the heap makes for one shared request that is bigger than the [policy's block
    /// size](Policy::block_size): its size is the request's. It chains no dedicated-allocation
    /// info.
    Personal,
    /// A block made for one buffer the caller asked a [dedicated](Request::dedicated) block for,
    /// with the value it gave.
    Dedicated(&'a D),
}

impl<D> Clone for BlockKind<'_, D> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<D> Copy for BlockKind<'_, D> {}

/// The thin adapter between the heap and a GPU API: it makes and destroys blocks and nothing else.
///
/// ```
/// use heapr::{BlockKind, HeapBackend};
///
/// struct Counting(u32);
/// impl HeapBackend for Counting {
///     type Block = u32;
///     type Err = ();
///     type DedicatedTo = ();
///     fn create_block(&mut self, _: u32, _: u64, _: BlockKind<'_, ()>) -> Result<u32, ()> {
///         self.0 += 1;
///         Ok(self.0)
///     }
///     fn destroy_block(&mut self, _: u32) {}
///     fn mapped_ptr(&self, _: &u32) -> Option<*mut u8> {
///         None
///     }
/// }
///
/// assert_eq!(Counting(0).create_block(0, 64, BlockKind::Shared), Ok(1));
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

    /// Make a block of `size` bytes in `memory_type`; `kind` says what the block is for (a
    /// personal and a dedicated block are each their own device memory, so a backend that counts
    /// allocations counts them apart from the shared blocks, and only a dedicated one chains a
    /// dedicated-allocation info).
    ///
    /// # Errors
    ///
    /// The backend's own error. The heap makes no change when it gets one.
    fn create_block(
        &mut self,
        memory_type: u32,
        size: u64,
        kind: BlockKind<'_, Self::DedicatedTo>,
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
    /// `request` bytes; `open_blocks` is how many shared blocks of that type are open. The heap
    /// asks it for every shared request, before it searches the open blocks.
    ///
    /// A request bigger than the answer gets a [personal](Commit::Personal) block of its own size
    /// instead, and the open blocks are not searched, as in gpu-allocator. A policy may answer
    /// `request` itself to open a shared block sized to the need, for instance when the memory
    /// that is left is too little for a whole block. A fresh block starts at offset 0, so the
    /// request's alignment needs no room. The policy and the `admit` closure of [`Heap::alloc`]
    /// own any budget: the heap has none.
    fn block_size(&self, memory_type: u32, open_blocks: usize, request: u64) -> u64;

    /// Whether to keep a shared block that has just become empty, rather than destroy it.
    /// `block_size` is the emptied block's size, `open_blocks` the shared blocks open in that type
    /// (this one included) and `empty_bytes` the bytes held by the type's empty blocks (this one
    /// included). Keeping the last block of a type is `open_blocks == 1`. [`Heap::trim`] destroys
    /// what was kept. A personal or dedicated block is always destroyed when its allocation is
    /// freed.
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
/// use heapr::{BlockKind, HeapBackend, Request};
///
/// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = u32;
/// # fn create_block(&mut self, _: u32, _: u64, _: BlockKind<'_, u32>) -> Result<(), ()> { Ok(()) }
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
/// assert_eq!(Commit::Personal(500).new_bytes(), 500);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// A block of the request's own, of this many bytes, because the caller
    /// [asked](Request::dedicated) for one.
    Own(u64),
    /// A personal block of this many bytes (the request's size): the request is bigger than the
    /// [policy's block size](Policy::block_size), so it gets a block of its own, which is not a
    /// shared block and is destroyed when the allocation is freed.
    Personal(u64),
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
            Self::Own(size) | Self::Personal(size) => size,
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

/// How an [`Allocation`] is placed, from [`Allocation::kind`].
///
/// ```
/// use heapr::AllocationKind;
///
/// assert_ne!(AllocationKind::Personal, AllocationKind::Dedicated);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocationKind {
    /// A range of a shared block.
    Shared,
    /// A block of its own that the heap made because the request was bigger than the policy's
    /// block size ([`Commit::Personal`]).
    Personal,
    /// A block of its own that the caller asked for ([`Request::dedicated`]).
    Dedicated,
}

/// A live allocation, to be given back to [`Heap::free`]. It is not `Clone`, so it can be freed
/// only once; dropping it without freeing leaves its range in use for good.
///
/// ```
/// # use heapr::*;
/// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = ();
/// # fn create_block(&mut self, _: u32, _: u64, _: BlockKind<'_, ()>) -> Result<(), ()> { Ok(()) }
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
    kind: AllocationKind,
    /// `None` for a personal or dedicated block, where the whole block is the allocation.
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

    /// Whether the caller asked for a block of its own ([`Request::dedicated`]). A [personal
    /// block](AllocationKind::Personal) is also a block of the allocation's own, but this is
    /// `false` for it, as gpu-allocator's `is_dedicated` is: counters of pooled and dedicated
    /// allocations that follow it count a personal block as pooled. Use [`kind`](Self::kind) to
    /// tell the three apart.
    #[must_use]
    pub fn is_dedicated(&self) -> bool {
        self.kind == AllocationKind::Dedicated
    }

    /// How the allocation is placed: in a shared block, in a personal block or in a dedicated
    /// one.
    #[must_use]
    pub fn kind(&self) -> AllocationKind {
        self.kind
    }
}

/// What a heap holds, from [`Heap::stats`].
///
/// ```
/// assert_eq!(heapr::HeapStats::default().blocks, 0);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeapStats {
    /// Blocks open: shared, personal and dedicated.
    pub blocks: usize,
    /// Of those, shared blocks that nothing is allocated from (kept by the policy).
    pub empty_blocks: usize,
    /// Bytes of every open block.
    pub block_bytes: u64,
    /// Bytes allocated: the sizes of the live allocations.
    pub used_bytes: u64,
}

/// What one memory type holds, from [`Heap::type_stats`]. [`HeapStats`] is these summed over
/// [`Heap::types`].
///
/// ```
/// assert_eq!(heapr::TypeStats::default().shared_blocks, 0);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TypeStats {
    /// Shared blocks open, empty ones included: the `open_blocks` the policy sees.
    pub shared_blocks: usize,
    /// Of those, the ones nothing is allocated from (kept by the policy).
    pub empty_blocks: usize,
    /// Bytes of the shared blocks.
    pub shared_bytes: u64,
    /// Bytes of the shared blocks that live allocations hold: the sum of their sizes, as
    /// [`RangeStats::used`](crate::RangeStats::used) counts it.
    pub shared_used: u64,
    /// Personal blocks open, one per live personal allocation.
    pub personal_blocks: usize,
    /// Bytes of the personal blocks, all in use.
    pub personal_bytes: u64,
    /// Dedicated blocks open, one per live dedicated allocation.
    pub dedicated_blocks: usize,
    /// Bytes of the dedicated blocks, all in use.
    pub dedicated_bytes: u64,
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
    /// A dedicated block, which the caller asked for.
    Own(Own<B>),
    /// A personal block, which the heap made for a request bigger than the policy's block size.
    Personal(Own<B>),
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

    /// The capacities of the shared blocks with no live allocation, summed.
    fn empty_bytes(&self) -> u64 {
        self.slots
            .iter()
            .filter_map(|s| match &s.block {
                Some(Block::Shared(b)) if b.range.live() == 0 => Some(b.range.capacity()),
                _ => None,
            })
            .sum()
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
/// - so does a personal block, the one made for a shared request whose size is more than the
///   [policy's block size](Policy::block_size), which gpu-allocator tests before it searches the
///   open blocks. It is not a shared block: it is not in [`open_blocks`](Self::open_blocks), it
///   holds no other allocation and it is destroyed when its allocation is freed;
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

    /// Shared blocks open in `memory_type`, empty ones included; personal and dedicated blocks
    /// are not counted. This is the `open_blocks` the policy sees.
    #[must_use]
    pub fn open_blocks(&self, memory_type: u32) -> usize {
        self.types.get(&memory_type).map_or(0, |t| t.shared)
    }

    /// What [`alloc`](Self::alloc) would commit for this request, changing nothing: the dry run
    /// that lets a budget guard run before the allocation, without a mirror of the heap. For a
    /// shared request it asks the policy's [`block_size`](Policy::block_size) first: a request
    /// bigger than the answer is [`Commit::Personal`], and only then are the open blocks searched.
    ///
    /// # Errors
    ///
    /// [`BadRequest`] for a zero size or an alignment that is not a power of two.
    ///
    /// ```
    /// # use heapr::*;
    /// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = ();
    /// # fn create_block(&mut self, _: u32, _: u64, _: BlockKind<'_, ()>)
    /// #     -> Result<(), ()> { Ok(()) }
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
        let open_blocks = open.map_or(0, |t| t.shared);
        let block_size = self
            .policy
            .block_size(req.memory_type, open_blocks, req.size);
        if req.size > block_size {
            return Ok(Commit::Personal(req.size));
        }
        let fits = open.is_some_and(|t| {
            t.slots.iter().rev().any(|slot| match &slot.block {
                Some(Block::Shared(b)) => b.range.fits(req.size, req.align),
                _ => false,
            })
        });
        if fits {
            return Ok(Commit::InOpenBlock);
        }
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
        let made = |block: BlockId,
                    offset: u64,
                    size: u64,
                    kind: AllocationKind,
                    region: Option<Region>| Allocation {
            heap,
            block,
            memory_type,
            offset,
            size,
            kind,
            region,
        };
        match commit {
            Commit::Own(size) => {
                let dedicated = req
                    .dedicated
                    .as_ref()
                    .expect("heapr: the plan is Own only for a dedicated request");
                let backing = self
                    .backend
                    .create_block(memory_type, size, BlockKind::Dedicated(dedicated))
                    .map_err(HeapErr::Backend)?;
                let slots = self.types.entry(memory_type).or_insert_with(TypeSlots::new);
                let first_empty = slots.slots.iter().position(|s| s.block.is_none());
                let block =
                    slots.place(memory_type, first_empty, Block::Own(Own { backing, size }));
                Ok(made(block, 0, size, AllocationKind::Dedicated, None))
            }
            Commit::Personal(size) => {
                let backing = self
                    .backend
                    .create_block(memory_type, size, BlockKind::Personal)
                    .map_err(HeapErr::Backend)?;
                let slots = self.types.entry(memory_type).or_insert_with(TypeSlots::new);
                let first_empty = slots.slots.iter().position(|s| s.block.is_none());
                let block = slots.place(
                    memory_type,
                    first_empty,
                    Block::Personal(Own { backing, size }),
                );
                Ok(made(block, 0, size, AllocationKind::Personal, None))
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
                Ok(made(
                    block,
                    region.offset,
                    region.size,
                    AllocationKind::Shared,
                    Some(region),
                ))
            }
            Commit::NewBlock { block_size, .. } => {
                let backing = self
                    .backend
                    .create_block(memory_type, block_size, BlockKind::Shared)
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
                Ok(made(
                    block,
                    region.offset,
                    region.size,
                    AllocationKind::Shared,
                    Some(region),
                ))
            }
        }
    }

    /// Give an allocation back. A dedicated or personal block is destroyed. A shared range is
    /// merged with its free neighbours, and if that empties its block the policy's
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
            let (Block::Own(own) | Block::Personal(own)) = slots.take(slot) else {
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
        let empty_bytes = slots.empty_bytes();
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
            Some(Block::Own(b) | Block::Personal(b)) => &b.backing,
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

    /// What the heap holds now: [`type_stats`](Self::type_stats) summed over
    /// [`types`](Self::types).
    #[must_use]
    pub fn stats(&self) -> HeapStats {
        self.types()
            .map(|t| self.type_stats(t))
            .fold(HeapStats::default(), |mut sum, t| {
                sum.blocks += t.shared_blocks + t.personal_blocks + t.dedicated_blocks;
                sum.empty_blocks += t.empty_blocks;
                sum.block_bytes += t.shared_bytes + t.personal_bytes + t.dedicated_bytes;
                sum.used_bytes += t.shared_used + t.personal_bytes + t.dedicated_bytes;
                sum
            })
    }

    /// The memory types the heap has slots for: every type a block was ever made in, in
    /// increasing order, even if all its blocks are gone since.
    pub fn types(&self) -> impl Iterator<Item = u32> {
        self.types.keys().copied()
    }

    /// What `memory_type` holds now; all zero for a type the heap has no slots for.
    ///
    /// ```
    /// # use heapr::*;
    /// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = ();
    /// # fn create_block(&mut self, _: u32, _: u64, _: BlockKind<'_, ()>)
    /// #     -> Result<(), ()> { Ok(()) }
    /// # fn destroy_block(&mut self, _: ()) {}
    /// # fn mapped_ptr(&self, _: &()) -> Option<*mut u8> { None } }
    /// # struct P; impl Policy for P { fn block_size(&self, _: u32, _: usize, _: u64) -> u64 { 1024 }
    /// # fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool { false } }
    /// let mut heap = Heap::new(B, P);
    /// let big = heap.alloc(&Request::<B>::shared(2, 4096, 1), |_| Ok::<(), ()>(())).unwrap();
    /// assert_eq!(big.kind(), AllocationKind::Personal);
    /// let stats = heap.type_stats(2);
    /// assert_eq!(stats.personal_blocks, 1);
    /// assert_eq!((stats.personal_bytes, stats.shared_blocks), (4096, 0));
    /// assert_eq!(heap.types().collect::<Vec<_>>(), [2]);
    /// ```
    #[must_use]
    pub fn type_stats(&self, memory_type: u32) -> TypeStats {
        let mut stats = TypeStats::default();
        let Some(slots) = self.types.get(&memory_type) else {
            return stats;
        };
        for block in slots.slots.iter().filter_map(|s| s.block.as_ref()) {
            match block {
                Block::Shared(b) => {
                    stats.shared_blocks += 1;
                    stats.empty_blocks += usize::from(b.range.live() == 0);
                    stats.shared_bytes += b.range.capacity();
                    stats.shared_used += b.range.used();
                }
                Block::Personal(b) => {
                    stats.personal_blocks += 1;
                    stats.personal_bytes += b.size;
                }
                Block::Own(b) => {
                    stats.dedicated_blocks += 1;
                    stats.dedicated_bytes += b.size;
                }
            }
        }
        stats
    }

    /// The bytes [`trim`](Self::trim) would free in `memory_type` now: the capacities of its
    /// shared blocks with no live allocation, the ones the policy's
    /// [`retain_empty`](Policy::retain_empty) kept. Personal and dedicated blocks are never
    /// counted, and an unknown type is 0. It destroys nothing.
    ///
    /// ```
    /// # use heapr::*;
    /// # struct B; impl HeapBackend for B { type Block = (); type Err = (); type DedicatedTo = ();
    /// # fn create_block(&mut self, _: u32, _: u64, _: BlockKind<'_, ()>)
    /// #     -> Result<(), ()> { Ok(()) }
    /// # fn destroy_block(&mut self, _: ()) {}
    /// # fn mapped_ptr(&self, _: &()) -> Option<*mut u8> { None } }
    /// # struct P; impl Policy for P { fn block_size(&self, _: u32, _: usize, _: u64) -> u64 { 1024 }
    /// # fn retain_empty(&self, _: u32, _: u64, _: usize, _: u64) -> bool { true } }
    /// let mut heap = Heap::new(B, P);
    /// let a = heap.alloc(&Request::<B>::shared(2, 100, 1), |_| Ok::<(), ()>(())).unwrap();
    /// assert_eq!(heap.empty_bytes(2), 0);
    /// heap.free(a);
    /// assert_eq!(heap.empty_bytes(2), 1024);
    /// assert_eq!(heap.empty_bytes(7), 0);
    /// assert_eq!(heap.trim(), 1024);
    /// assert_eq!(heap.empty_bytes(2), 0);
    /// ```
    #[must_use]
    pub fn empty_bytes(&self, memory_type: u32) -> u64 {
        let Some(slots) = self.types.get(&memory_type) else {
            return 0;
        };
        slots.empty_bytes()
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
                Some(Block::Own(b) | Block::Personal(b)) => backend.destroy_block(b.backing),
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
                Some(Block::Own(b) | Block::Personal(b)) => core::mem::forget(b.backing),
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
                (&s.block, allocation.kind),
                (Some(Block::Shared(_)), AllocationKind::Shared)
                    | (Some(Block::Own(_)), AllocationKind::Dedicated)
                    | (Some(Block::Personal(_)), AllocationKind::Personal)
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
