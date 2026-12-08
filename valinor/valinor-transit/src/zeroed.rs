//! Arrays that read as zeros and become memory only where they are written.
//!
//! A search's labels span every stop of the snapshot, but a search reaches few of them.
//! These arrays are anonymous memory maps: the kernel backs a page only once it is written,
//! and an unwritten page reads as zeros. Each array counts the pages it has written, so what
//! the labels report holding is what they hold, not what they span.
//!
//! The RAPTOR labels use them, as do the per-stop arrays of the street searches in
//! `valinor-walk` and the [`crate::StopTable`]s they fill: anything per stop that a search
//! keeps per worker. A zero must be a stale entry: typically a stamp no search has, as the
//! labels' versions never are zero. See "Serving the planet" in `docs/transit.md`.

use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::OnceLock;

use memmap2::MmapMut;

/// The page size, the granularity at which written memory is counted, read from the system once.
///
/// It differs between systems running the same build: 16 KiB on Apple's systems and some
/// Android devices, 4 KiB on others, 64 KiB under some Linux kernels. Where it can't be read
/// (not unix), or reads as something other than a power of two, it is taken as 4 KiB.
fn page_size() -> usize {
    static PAGE_SIZE: OnceLock<usize> = OnceLock::new();
    *PAGE_SIZE.get_or_init(|| {
        #[cfg(unix)]
        {
            // SAFETY: `sysconf` reads a system setting; it has no preconditions.
            let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if let Ok(size) = usize::try_from(size)
                && size.is_power_of_two()
            {
                return size;
            }
        }
        4 * 1024
    })
}

/// A type whose all-zero bytes are a valid value.
///
/// # Safety
///
/// Zeroed memory must be a valid value of the type: its fields are integers, newtypes of
/// integers, `MaybeUninit`, or enums with a `repr` whose zero discriminant is a variant.
///
/// Its alignment must be at most the page size (4 KiB or more), since an array's cells start
/// at a page-aligned map; every type of ordinary alignment is. [`ZeroedArray::resize`] asserts
/// it against the page size the system reports at run time.
pub unsafe trait Zeroable: Copy {}

// SAFETY: integers.
unsafe impl Zeroable for u8 {}
// SAFETY: integers.
unsafe impl Zeroable for u32 {}
// SAFETY: integers.
unsafe impl Zeroable for i32 {}
// SAFETY: integers.
unsafe impl Zeroable for u64 {}
// SAFETY: a pair of values that are valid as zeros is valid as zeros.
unsafe impl<A: Zeroable, B: Zeroable> Zeroable for (A, B) {}

/// A fixed-length array of `T`, all zeros until written, that knows how much it has written.
///
/// Growing it maps a new, zeroed array: earlier contents aren't kept.
pub struct ZeroedArray<T> {
    /// The first cell, in `map`; dangling while there is no map.
    cells: NonNull<T>,
    len: usize,
    /// The cells `map` holds, at least `len`.
    capacity: usize,
    map: Option<MmapMut>,
    /// One bit per page of `map` written since it was mapped or last released.
    written: Vec<u64>,
    written_pages: usize,
    /// The page size's base-two logarithm ([`page_size`]), kept here to count pages by shifting.
    page_shift: u32,
    _cells: PhantomData<T>,
}

// SAFETY: the array owns its cells, as a `Vec<T>` does: `cells` points into the map it owns,
// and is only dereferenced through `&self` (shared) or `&mut self` (exclusive).
unsafe impl<T: Send> Send for ZeroedArray<T> {}
// SAFETY: as above; `&self` gives only shared access to the cells.
unsafe impl<T: Sync> Sync for ZeroedArray<T> {}

impl<T> ZeroedArray<T> {
    /// An empty array, which holds no memory.
    pub fn new() -> Self {
        Self {
            cells: NonNull::dangling(),
            len: 0,
            capacity: 0,
            map: None,
            written: Vec::new(),
            written_pages: 0,
            page_shift: page_size().trailing_zeros(),
            _cells: PhantomData,
        }
    }

    /// Bytes of memory the array holds: the pages written since it was mapped or released.
    pub fn resident_bytes(&self) -> usize {
        (self.written_pages << self.page_shift) + self.written.capacity() * size_of::<u64>()
    }
}

impl<T: Zeroable> ZeroedArray<T> {
    /// Makes the array `len` cells long.
    ///
    /// Cells within the old length keep their contents, unless the array had to grow past
    /// what it has mapped: then every cell reads as zeros.
    ///
    /// # Panics
    ///
    /// If the system refuses the memory map (address space, not memory: nothing is written),
    /// or `T` is aligned beyond the page size (see [`Zeroable`]).
    pub fn resize(&mut self, len: usize) {
        assert!(
            align_of::<T>() <= 1 << self.page_shift,
            "zeroed cells aligned to {} bytes, beyond the {}-byte page",
            align_of::<T>(),
            1_usize << self.page_shift
        );
        if len > self.capacity {
            let bytes = len
                .checked_mul(size_of::<T>())
                .unwrap_or_else(|| panic!("{len} zeroed cells overflow the address space"));
            let map = MmapMut::map_anon(bytes)
                .unwrap_or_else(|error| panic!("mapping {bytes} bytes of zeroed cells: {error}"));
            // Pages are counted one by one, so they must stay that size.
            #[cfg(target_os = "linux")]
            {
                // A kernel without transparent huge pages has nothing to turn off, and says so
                // with an error; the count is then right as it is.
                let _ = map.advise(memmap2::Advice::NoHugePage);
            }
            self.cells = NonNull::new(map.as_ptr().cast::<T>().cast_mut())
                .unwrap_or_else(|| unreachable!("a memory map is never at address zero"));
            self.map = Some(map);
            self.capacity = len;
            self.written = vec![0; bytes.div_ceil(1 << self.page_shift).div_ceil(64)];
            self.written_pages = 0;
        }
        self.len = len;
    }

    /// A cell to write. Its page counts as held from now until [`Self::release`].
    ///
    /// # Panics
    ///
    /// If `index` is out of bounds.
    #[inline]
    pub fn get_mut(&mut self, index: usize) -> &mut T {
        assert!(index < self.len, "cell {index} of {}", self.len);
        let start = index * size_of::<T>();
        self.mark(start >> self.page_shift);
        self.mark((start + size_of::<T>() - 1) >> self.page_shift);
        // SAFETY: `index < len <= capacity`, so the cell lies in the map, which is page-aligned
        // and so aligned for `T` (`resize` checked). Its bytes are zeros or a `T` written here, both valid `T`s.
        // `&mut self` makes this the only reference to it.
        unsafe { &mut *self.cells.as_ptr().add(index) }
    }

    #[inline]
    fn mark(&mut self, page: usize) {
        let word = &mut self.written[page / 64];
        let bit = 1 << (page % 64);
        if *word & bit == 0 {
            *word |= bit;
            self.written_pages += 1;
        }
    }

    /// Gives every page back to the system. Every cell reads as zeros again.
    ///
    /// The array keeps its length, so it costs nothing to use again. On Linux and Android it
    /// keeps its address range too; elsewhere it maps a new one.
    ///
    /// # Panics
    ///
    /// If the system refuses the advice, which it does only for a bad range,
    /// or refuses a new map (address space, not memory).
    pub fn release(&mut self) {
        if self.written_pages == 0 {
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(map) = &self.map {
            // SAFETY: `&mut self` means no reference into the map is alive. On Linux,
            // `MADV_DONTNEED` on a private anonymous map makes its pages read as zeros,
            // a valid `T` (`Zeroable`).
            unsafe { map.unchecked_advise(memmap2::UncheckedAdvice::DontNeed) }
                .unwrap_or_else(|error| panic!("releasing zeroed cells: {error}"));
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            // Only Linux promises that `MADV_DONTNEED` zeros a private anonymous map. Darwin
            // (iOS, macOS) takes it as a hint and keeps the pages' contents, so stale cells
            // would read as current. A new map is zeros everywhere; dropping the old one
            // gives its pages back. The new map is made first, so if the system refuses it
            // the array is left as it was.
            let mut fresh = Self::new();
            fresh.resize(self.len);
            *self = fresh;
        }
        self.written.fill(0);
        self.written_pages = 0;
    }
}

impl<T> Default for ZeroedArray<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Zeroable> std::ops::Deref for ZeroedArray<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: `cells` is dangling only when `len` is zero; otherwise the first `len` cells
        // lie in the map, aligned, each zeros or a written `T`, both valid (`Zeroable`).
        // Writing needs `&mut self`, which this borrow excludes.
        unsafe { std::slice::from_raw_parts(self.cells.as_ptr(), self.len) }
    }
}

impl<T> std::fmt::Debug for ZeroedArray<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZeroedArray")
            .field("len", &self.len)
            .field("capacity", &self.capacity)
            .field("resident_bytes", &self.resident_bytes())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "beyond the")]
    fn a_type_aligned_beyond_the_page_is_refused() {
        // Beyond every page size in use, so its cells couldn't all be aligned in a map.
        #[derive(Clone, Copy)]
        #[repr(align(1048576))]
        struct Huge;
        // SAFETY: no bytes.
        unsafe impl Zeroable for Huge {}
        ZeroedArray::<Huge>::new().resize(1);
    }

    #[test]
    fn an_array_holds_only_the_pages_it_writes() {
        let mut array = ZeroedArray::<u64>::new();
        array.resize(64 * 1024 * 1024);
        assert!(array.iter().step_by(4096).all(|&cell| cell == 0));
        let bitmap = array.resident_bytes();
        assert!(bitmap < 64 * 1024, "only the bitmap: {bitmap}");
        *array.get_mut(10) = 7;
        *array.get_mut(11) = 8;
        *array.get_mut(40_000_000) = 9;
        assert_eq!(array.resident_bytes(), bitmap + 2 * page_size());
        assert_eq!((array[10], array[11], array[40_000_000]), (7, 8, 9));
    }

    #[test]
    fn a_cell_across_two_pages_counts_both() {
        #[derive(Clone, Copy)]
        struct Wide([u8; 3000]);
        // SAFETY: an array of bytes.
        unsafe impl Zeroable for Wide {}
        let mut array = ZeroedArray::<Wide>::new();
        array.resize(4 * page_size() / 3000 + 1);
        let bitmap = array.resident_bytes();
        // A power of two is never a multiple of 3000, so this cell spans the first page
        // boundary.
        array.get_mut(page_size() / 3000).0[0] = 1;
        assert_eq!(array.resident_bytes(), bitmap + 2 * page_size());
    }

    #[test]
    fn released_pages_read_as_zeros_and_count_as_nothing() {
        let mut array = ZeroedArray::<u32>::new();
        array.resize(1_000_000);
        let bitmap = array.resident_bytes();
        *array.get_mut(5) = 1;
        *array.get_mut(999_999) = 2;
        array.release();
        assert_eq!(array.resident_bytes(), bitmap);
        assert_eq!(array.len(), 1_000_000);
        assert_eq!((array[5], array[999_999]), (0, 0));
        *array.get_mut(5) = 3;
        assert_eq!(array[5], 3);
        assert_eq!(array.resident_bytes(), bitmap + page_size());
    }

    #[test]
    fn growing_maps_anew_and_shrinking_keeps_the_map() {
        let mut array = ZeroedArray::<u32>::new();
        array.resize(10);
        *array.get_mut(3) = 1;
        array.resize(5);
        assert_eq!(array[3], 1, "shrinking keeps contents");
        array.resize(10);
        assert_eq!(array[3], 1, "within the map, contents stay");
        array.resize(100_000);
        assert_eq!(array[3], 0, "past the map, a new one");
        assert_eq!(array.resident_bytes(), array.written.capacity() * 8);
    }
}
