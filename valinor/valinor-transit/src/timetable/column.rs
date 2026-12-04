//! The arrays a window is made of: owned on the heap, or sections of a mapped window file.
//!
//! The route scan reads a [`Column`] as a plain slice, whichever it is: dereferencing one is a
//! pointer and a length, as it is for a `Vec`, so mapping a window changes nothing in the scan.
//!
//! While a window is built, its arrays grow through a [`Sink`]: a `Vec` for a window or overlay
//! on the heap, or a [`Spill`] that writes to a file as it goes, holding only a bounded buffer.

use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr::NonNull;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::sync::Arc;

use memmap2::Mmap;

use crate::ids::{StopId, TripId};

/// A type whose values are plain bytes, so an array of them can be written out and mapped back.
///
/// # Safety
///
/// An implementor must have no padding, no pointers or references, no interior mutability,
/// and every bit pattern of its size must be a valid value.
pub(crate) unsafe trait Plain: Copy + Send + Sync + 'static {}

// SAFETY: integers are plain bytes.
unsafe impl Plain for u8 {}
// SAFETY: as above.
unsafe impl Plain for u32 {}
// SAFETY: as above.
unsafe impl Plain for i32 {}
// SAFETY: `#[repr(transparent)]` over a `u32`, with no validation, so any `u32` is valid.
unsafe impl Plain for StopId {}
// SAFETY: as above.
unsafe impl Plain for TripId {}

/// The bytes of a slice of plain values, as they are in memory.
pub(crate) fn as_bytes<T: Plain>(values: &[T]) -> &[u8] {
    // SAFETY: `Plain` values have no padding, so every byte of the slice is initialized,
    // and `u8` has no alignment requirement.
    unsafe { core::slice::from_raw_parts(values.as_ptr().cast::<u8>(), size_of_val(values)) }
}

/// What keeps a column's memory alive.
enum Owner<T> {
    Heap(#[expect(dead_code, reason = "held only to keep the buffer alive")] Vec<T>),
    Mapped(Arc<Mmap>),
}

/// A read-only array of plain values, on the heap or in a mapped file.
pub(crate) struct Column<T: Plain> {
    ptr: NonNull<T>,
    len: usize,
    owner: Owner<T>,
}

// SAFETY: a column is an immutable slice of `Send + Sync` values, and its owner (a `Vec` of them
// or a shared read-only mapping) is both.
unsafe impl<T: Plain> Send for Column<T> {}
// SAFETY: as above.
unsafe impl<T: Plain> Sync for Column<T> {}

impl<T: Plain> Column<T> {
    /// A section of a mapped file, or `None` if it's outside the file, misaligned for `T`,
    /// or not a whole number of values.
    pub(crate) fn mapped(map: &Arc<Mmap>, start: usize, bytes: usize) -> Option<Self> {
        let end = start.checked_add(bytes)?;
        let section = map.get(start..end)?;
        if !bytes.is_multiple_of(size_of::<T>())
            || section.as_ptr().align_offset(align_of::<T>()) != 0
        {
            return None;
        }
        Some(Self {
            ptr: NonNull::new(section.as_ptr().cast::<T>().cast_mut())?,
            len: bytes / size_of::<T>(),
            owner: Owner::Mapped(Arc::clone(map)),
        })
    }
}

impl<T: Plain> From<Vec<T>> for Column<T> {
    fn from(mut values: Vec<T>) -> Self {
        Self {
            // A `Vec`'s pointer is never null, and moving the `Vec` doesn't move its buffer.
            ptr: NonNull::new(values.as_mut_ptr()).unwrap_or(NonNull::dangling()),
            len: values.len(),
            owner: Owner::Heap(values),
        }
    }
}

impl<T: Plain> Deref for Column<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: `ptr` and `len` describe memory that `owner` keeps alive and unchanged for as
        // long as this column exists: a `Vec`'s buffer, which is never modified once owned here,
        // or a section of a read-only mapping, checked in bounds and aligned for `T` by
        // `Column::mapped`. Every bit pattern is a valid `T`, since `T: Plain`.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Plain> Clone for Column<T> {
    fn clone(&self) -> Self {
        match &self.owner {
            Owner::Heap(_) => Self::from(self.to_vec()),
            Owner::Mapped(map) => Self {
                ptr: self.ptr,
                len: self.len,
                owner: Owner::Mapped(Arc::clone(map)),
            },
        }
    }
}

impl<T: Plain> Default for Column<T> {
    fn default() -> Self {
        Self::from(Vec::new())
    }
}

impl<T: Plain + fmt::Debug> fmt::Debug for Column<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = match self.owner {
            Owner::Heap(_) => "heap",
            Owner::Mapped(_) => "mapped",
        };
        f.debug_struct("Column")
            .field("len", &self.len)
            .field("in", &place)
            .finish_non_exhaustive()
    }
}

/// Somewhere a growing array is written: a `Vec`, or a [`Spill`] to a file.
pub(crate) trait Sink<T: Plain> {
    /// How many values have been written.
    fn len(&self) -> usize;

    /// Writes one value.
    fn push(&mut self, value: T);

    /// Writes `count` copies of a value.
    fn extend_repeat(&mut self, value: T, count: usize);
}

impl<T: Plain> Sink<T> for Vec<T> {
    fn len(&self) -> usize {
        Vec::len(self)
    }

    fn push(&mut self, value: T) {
        Vec::push(self, value);
    }

    fn extend_repeat(&mut self, value: T, count: usize) {
        self.extend(core::iter::repeat_n(value, count));
    }
}

/// How many bytes a [`Spill`] holds before writing them out.
const SPILL_BUFFER_BYTES: usize = 8 << 20;

/// An array written to a file as it grows, from the file's current position.
///
/// Only a bounded buffer is held. A write that fails is kept and reported by [`Spill::finish`];
/// until then values are still counted, so offsets into the array stay consistent.
pub(crate) struct Spill<T: Plain> {
    file: File,
    written: usize,
    buffer: Vec<T>,
    error: Option<io::Error>,
    values: PhantomData<T>,
}

impl<T: Plain> Spill<T> {
    /// Writes to `file` from its current position.
    pub(crate) fn new(file: File) -> Self {
        Self {
            file,
            written: 0,
            buffer: Vec::with_capacity(Self::capacity()),
            error: None,
            values: PhantomData,
        }
    }

    fn capacity() -> usize {
        (SPILL_BUFFER_BYTES / size_of::<T>()).max(1)
    }

    fn flush(&mut self) {
        if self.error.is_none()
            && let Err(error) = self.file.write_all(as_bytes(&self.buffer))
        {
            self.error = Some(error);
        }
        self.written += self.buffer.len();
        self.buffer.clear();
    }

    /// Writes out what is buffered, and returns the file rewound to where it started,
    /// with how many bytes were written.
    ///
    /// # Errors
    ///
    /// The first write that failed, or a failure to rewind.
    pub(crate) fn finish(mut self) -> io::Result<(File, u64)> {
        self.flush();
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        let bytes = u64::try_from(self.written * size_of::<T>())
            .map_err(|_| io::Error::other("a window section is too large"))?;
        self.file.seek(SeekFrom::Current(
            -i64::try_from(bytes).map_err(io::Error::other)?,
        ))?;
        Ok((self.file, bytes))
    }
}

impl<T: Plain> Sink<T> for Spill<T> {
    fn len(&self) -> usize {
        self.written + self.buffer.len()
    }

    fn push(&mut self, value: T) {
        self.buffer.push(value);
        if self.buffer.len() >= Self::capacity() {
            self.flush();
        }
    }

    fn extend_repeat(&mut self, value: T, count: usize) {
        let mut left = count;
        while left > 0 {
            let take = left.min(Self::capacity() - self.buffer.len());
            self.buffer.extend(core::iter::repeat_n(value, take));
            left -= take;
            if self.buffer.len() >= Self::capacity() {
                self.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn a_spill_writes_what_was_pushed_in_order() {
        let file = tempfile::tempfile().expect("temporary file");
        let mut spill = Spill::<u32>::new(file);
        let many: Vec<u32> = (0..3_000_000).collect();
        spill.push(7);
        for &value in &many {
            spill.push(value);
        }
        spill.extend_repeat(9, 5);
        assert_eq!(spill.len(), 1 + many.len() + 5);
        let (mut file, bytes) = spill.finish().expect("written");
        assert_eq!(bytes, (spill_len(&many) * 4) as u64);
        let mut read = Vec::new();
        file.read_to_end(&mut read).expect("read back");
        let values: Vec<u32> = read
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| u32::from_ne_bytes(b))
            .collect();
        assert_eq!(values[0], 7);
        assert_eq!(&values[1..=many.len()], many.as_slice());
        assert_eq!(&values[many.len() + 1..], &[9; 5]);
    }

    fn spill_len(many: &[u32]) -> usize {
        1 + many.len() + 5
    }

    #[test]
    fn a_heap_column_reads_as_its_vec_and_clones_deeply() {
        let column = Column::from(vec![1_i32, 2, 3]);
        let copy = column.clone();
        drop(column);
        assert_eq!(&*copy, &[1, 2, 3]);
        assert!(Column::<u8>::default().is_empty());
    }
}
