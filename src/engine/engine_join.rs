//! Find the matching records of a relationship with a bounded-memory,
//! disk-backed sort-merge join when the index and its matches might not fit
//! within `limits.engine_bytes`.
use super::{
    batches::LINE_CHUNK,
    check,
    matched::MatchLists,
    pairs::{Sides, over_pair_limit},
    qualify::qualified,
};
use crate::adapters::{read_exact_at, spill_directory, spill_file, spill_write_error};
use crate::admission::{MemoryPool, MemoryReservation, RunControl};
use crate::model::*;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Smallest buffered I/O chunk for one spill reader or writer.
const MIN_IO_BUFFER: usize = 2048;
/// Upper bound on a single buffered reader or writer chunk.
const MAX_IO_BUFFER: usize = 64 * 1024;
/// Minimum working memory required to run a two-way disk-backed merge join.
const MIN_WORK_BYTES: usize = 8 * MIN_IO_BUFFER;
/// Cap on working memory reserved by one join so large `engine_bytes` limits
/// do not eagerly reserve unneeded buffers.
const MAX_WORK_BYTES: usize = 32 << 20;
/// Serialized header bytes per sorted run entry (`key_len: u32` + `row: u32`).
const HEADER_BYTES: usize = 8;
/// Metadata bytes per entry in the in-memory sort arena (`offset`, `len`, `row`).
const ENTRY_META_BYTES: usize = 12;
/// Serialized bytes per spilled `(left_row, right_row)` pair.
const PAIR_BYTES: usize = 8;

/// Join `sides` within `limits.engine_bytes`, spilling sorted runs, skewed key
/// groups and matched pairs to delete-on-close temporary files in
/// `policy.spill_directory` (or the system temporary directory).
///
/// Returns each left record's qualified right positions in ascending source
/// order, the equal-key count per left record, and the total qualified pair
/// count.
pub(super) fn join(
    sides: &Sides<'_>,
    remaining_pairs: usize,
    policy: &Policy,
    cancel: &RunControl<'_>,
) -> Result<(MatchLists, Vec<u32>, usize)> {
    check(cancel)?;
    let pool = cancel.memory_pool();
    let left_len = sides.left.len();
    let right_len = sides.right.len();

    let base_res = pool.reserve("disk join state");
    let base_bytes = left_len.saturating_mul(2 * size_of::<u32>());
    base_res.try_grow(base_bytes)?;

    let mut equal_keys = vec![0u32; left_len];
    if left_len == 0 {
        return Ok((MatchLists::with_capacity(0), equal_keys, 0));
    }

    let work_budget = (pool.available() / 4 * 3).clamp(MIN_WORK_BYTES, MAX_WORK_BYTES);
    let work_res = pool.reserve("disk join workspace");
    work_res.try_grow(work_budget)?;

    let spill_dir = spill_directory(policy);
    let rel = sides.rel;

    // Validate right keys first (source order) and write sorted runs.
    let mut right_runs = build_runs(
        right_len,
        |i| {
            crate::scalar::canonical_key(
                rel.to_keys
                    .iter()
                    .map(|key| sides.target_value(i, &key.name)),
            )
        },
        work_budget,
        &pool,
        policy,
        &spill_dir,
        cancel,
    )?;

    // Validate left keys next (source order) and write sorted runs.
    let mut left_runs = build_runs(
        left_len,
        |i| {
            crate::scalar::canonical_key(
                rel.from_keys
                    .iter()
                    .map(|key| sides.key_value(i, &key.name)),
            )
        },
        work_budget,
        &pool,
        policy,
        &spill_dir,
        cancel,
    )?;

    if left_runs.runs.is_empty() || right_runs.runs.is_empty() {
        drop(left_runs);
        drop(right_runs);
        drop(work_res);
        let match_counts = vec![0u32; left_len];
        let (_, match_bytes, _) = MatchLists::exact_bytes(&match_counts);
        let result_res = pool.reserve("disk join matches");
        result_res.try_grow(match_bytes)?;
        let mut counts = match_counts;
        let found = MatchLists::from_counts_and_pairs(&mut counts, |_| Ok(()))?;
        return Ok((found, equal_keys, 0));
    }

    let reader_buf = (work_budget / 16).clamp(MIN_IO_BUFFER, MAX_IO_BUFFER);
    let reader_cost = reader_buf + size_of::<RunReader>() + size_of::<HeapEntry>();
    let merge_budget = work_budget
        .saturating_sub(6 * reader_buf)
        .max(2 * reader_buf);
    let max_total_readers = (merge_budget / reader_cost).max(2);
    let max_side_fan_in = (max_total_readers / 2).max(1);
    let reduce_fan_in = ((work_budget.saturating_sub(reader_buf)) / reader_cost).max(2);

    right_runs = reduce_runs(
        right_runs,
        max_side_fan_in,
        reduce_fan_in,
        reader_buf,
        &pool,
        policy,
        &spill_dir,
        cancel,
    )?;
    left_runs = reduce_runs(
        left_runs,
        max_side_fan_in,
        reduce_fan_in,
        reader_buf,
        &pool,
        policy,
        &spill_dir,
        cancel,
    )?;

    let mut match_counts = vec![0u32; left_len];
    let pair_mem_cap = (reader_buf / PAIR_BYTES).max(128);
    let group_cap = (reader_buf / size_of::<u32>()).max(64);
    let mut pair_sink = PairSink::new(pair_mem_cap, reader_buf);
    let mut total_pairs = 0usize;

    {
        let mut left_stream = MergeStream::new(left_runs, reader_buf, &pool, cancel)?;
        let mut right_stream = MergeStream::new(right_runs, reader_buf, &pool, cancel)?;
        let mut current_key = Vec::new();
        let current_key_res = pool.reserve("disk join group key");
        let mut left_chunk = Vec::with_capacity(group_cap);
        let mut right_chunk = Vec::with_capacity(group_cap);
        let mut steps = 0usize;

        while let (Some(lk), Some(rk)) = (left_stream.peek_key(), right_stream.peek_key()) {
            if steps % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            steps += 1;
            match lk.cmp(rk) {
                Ordering::Less => {
                    left_stream.advance(cancel)?;
                }
                Ordering::Greater => {
                    right_stream.advance(cancel)?;
                }
                Ordering::Equal => {
                    current_key.clear();
                    if lk.len() > current_key.capacity() {
                        current_key_res.try_resize(lk.len())?;
                        current_key.reserve_exact(lk.len());
                    }
                    current_key.extend_from_slice(lk);

                    let right_group = collect_group(
                        &mut right_stream,
                        &current_key,
                        group_cap,
                        reader_buf,
                        &pool,
                        policy,
                        &spill_dir,
                        cancel,
                    )?;
                    let right_count = right_group.len();
                    let mut checks = 0usize;

                    while left_stream.peek_key() == Some(current_key.as_slice()) {
                        left_chunk.clear();
                        while left_chunk.len() < group_cap
                            && left_stream.peek_key() == Some(current_key.as_slice())
                        {
                            let row = left_stream.current_row();
                            left_chunk.push(row);
                            equal_keys[row as usize] = right_count;
                            left_stream.advance(cancel)?;
                        }
                        match &right_group {
                            GroupList::InMemory(rights) => {
                                for &l in &left_chunk {
                                    let left_row = sides.left.at(l as usize);
                                    for &r in rights {
                                        if checks % LINE_CHUNK == 0 {
                                            check(cancel)?;
                                        }
                                        checks += 1;
                                        if qualified(rel, left_row, sides.right.at(r as usize))? {
                                            total_pairs += 1;
                                            if total_pairs > remaining_pairs {
                                                return Err(over_pair_limit(rel, policy));
                                            }
                                            match_counts[l as usize] += 1;
                                            pair_sink.push(l, r, &pool, policy, &spill_dir)?;
                                        }
                                    }
                                }
                            }
                            GroupList::Spilled { file, count } => {
                                let mut offset = 0u64;
                                let mut remaining_right = *count as usize;
                                while remaining_right > 0 {
                                    let take = remaining_right.min(group_cap);
                                    read_u32_chunk(file, offset, take, &mut right_chunk)?;
                                    offset += (take * size_of::<u32>()) as u64;
                                    remaining_right -= take;
                                    for &l in &left_chunk {
                                        let left_row = sides.left.at(l as usize);
                                        for &r in &right_chunk {
                                            if checks % LINE_CHUNK == 0 {
                                                check(cancel)?;
                                            }
                                            checks += 1;
                                            if qualified(rel, left_row, sides.right.at(r as usize))?
                                            {
                                                total_pairs += 1;
                                                if total_pairs > remaining_pairs {
                                                    return Err(over_pair_limit(rel, policy));
                                                }
                                                match_counts[l as usize] += 1;
                                                pair_sink.push(l, r, &pool, policy, &spill_dir)?;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pair_sink.finish(&spill_dir)?;
    // Free all sort/merge working memory before reserving the final MatchLists.
    drop(work_res);

    let (counted_pairs, match_bytes, _) = MatchLists::exact_bytes(&match_counts);
    debug_assert_eq!(counted_pairs, total_pairs);
    let replay_buf = pair_sink.replay_buffer_bytes();
    let result_res = pool.reserve("disk join matches");
    result_res.try_grow(match_bytes.saturating_add(replay_buf))?;

    let found = MatchLists::from_counts_and_pairs(&mut match_counts, |emit| {
        pair_sink.replay(emit, cancel)
    })?;
    Ok((found, equal_keys, total_pairs))
}

#[derive(Clone, Copy)]
struct RunSlice {
    start: u64,
    end: u64,
}

struct SideRuns {
    file: Option<File>,
    runs: Vec<RunSlice>,
    _run_res: MemoryReservation,
}

/// Sort entries in bounded memory chunks and flush each sorted run to a single
/// delete-on-close spill file.
#[allow(clippy::too_many_arguments)]
fn build_runs(
    count: usize,
    key_for: impl Fn(usize) -> Result<Option<String>>,
    work_budget: usize,
    pool: &Arc<MemoryPool>,
    policy: &Policy,
    spill_dir: &PathBuf,
    cancel: &AtomicBool,
) -> Result<SideRuns> {
    if count == 0 {
        return Ok(SideRuns {
            file: None,
            runs: Vec::new(),
            _run_res: pool.reserve("disk join sorted run index"),
        });
    }
    let io_buf = (work_budget / 8).clamp(MIN_IO_BUFFER, MAX_IO_BUFFER);
    let arena_budget = work_budget.saturating_sub(io_buf) / 3;
    let mut key_arena: Vec<u8> = Vec::new();
    let mut entries: Vec<(u32, u32, u32)> = Vec::new();
    let mut writer: Option<BufWriter<File>> = None;
    let mut file_offset = 0u64;
    let mut runs = Vec::new();
    let run_res = pool.reserve("disk join sorted run index");

    for i in 0..count {
        if i % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let Some(key) = key_for(i)? else {
            continue;
        };
        let key_bytes = key.as_bytes();
        let key_len = u32::try_from(key_bytes.len()).map_err(|_| {
            Error::new(
                "RESOURCE_LIMIT",
                Phase::Execution,
                "canonical join key exceeds 4 GiB",
            )
        })?;
        let entry_cost = key_bytes.len().saturating_add(ENTRY_META_BYTES);
        let used = key_arena
            .len()
            .saturating_add(entries.len().saturating_mul(ENTRY_META_BYTES));
        if !entries.is_empty() && used.saturating_add(entry_cost) > arena_budget {
            flush_run(
                &mut key_arena,
                &mut entries,
                &mut writer,
                io_buf,
                &mut file_offset,
                &mut runs,
                &run_res,
                pool,
                policy,
                spill_dir,
                cancel,
            )?;
        }
        let oversized = entry_cost > arena_budget;
        let large_key_res = pool.reserve("disk join oversized key");
        if oversized {
            large_key_res.try_grow(entry_cost.saturating_add(key.capacity()))?;
            key_arena.reserve_exact(key_bytes.len());
            entries.reserve_exact(1);
        }
        let offset = u32::try_from(key_arena.len()).map_err(|_| {
            Error::new(
                "RESOURCE_LIMIT",
                Phase::Execution,
                "join sort arena exceeds 4 GiB",
            )
        })?;
        key_arena.extend_from_slice(key_bytes);
        entries.push((offset, key_len, i as u32));
        if oversized {
            flush_run(
                &mut key_arena,
                &mut entries,
                &mut writer,
                io_buf,
                &mut file_offset,
                &mut runs,
                &run_res,
                pool,
                policy,
                spill_dir,
                cancel,
            )?;
        }
    }

    if !entries.is_empty() {
        flush_run(
            &mut key_arena,
            &mut entries,
            &mut writer,
            io_buf,
            &mut file_offset,
            &mut runs,
            &run_res,
            pool,
            policy,
            spill_dir,
            cancel,
        )?;
    }

    let file = match writer {
        Some(mut w) => {
            w.flush().map_err(|e| spill_write_error(&e, spill_dir))?;
            Some(
                w.into_inner()
                    .map_err(|e| spill_write_error(&e.into_error(), spill_dir))?,
            )
        }
        None => None,
    };
    Ok(SideRuns {
        file,
        runs,
        _run_res: run_res,
    })
}

#[allow(clippy::too_many_arguments)]
fn flush_run(
    key_arena: &mut Vec<u8>,
    entries: &mut Vec<(u32, u32, u32)>,
    writer: &mut Option<BufWriter<File>>,
    io_buf: usize,
    file_offset: &mut u64,
    runs: &mut Vec<RunSlice>,
    run_res: &MemoryReservation,
    pool: &Arc<MemoryPool>,
    policy: &Policy,
    spill_dir: &PathBuf,
    cancel: &AtomicBool,
) -> Result<()> {
    check(cancel)?;
    entries.sort_unstable_by(|a, b| {
        let ka = &key_arena[a.0 as usize..(a.0 + a.1) as usize];
        let kb = &key_arena[b.0 as usize..(b.0 + b.1) as usize];
        ka.cmp(kb).then_with(|| a.2.cmp(&b.2))
    });
    if writer.is_none() {
        let file = spill_file(policy)?;
        pool.mark_spilled();
        *writer = Some(BufWriter::with_capacity(io_buf, file));
    }
    let w = writer.as_mut().expect("spill writer initialized");
    let start = *file_offset;
    for (idx, &(off, len, row)) in entries.iter().enumerate() {
        if idx % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        let mut header = [0u8; HEADER_BYTES];
        header[..4].copy_from_slice(&len.to_le_bytes());
        header[4..8].copy_from_slice(&row.to_le_bytes());
        w.write_all(&header)
            .map_err(|e| spill_write_error(&e, spill_dir))?;
        let key = &key_arena[off as usize..(off + len) as usize];
        w.write_all(key)
            .map_err(|e| spill_write_error(&e, spill_dir))?;
        *file_offset += HEADER_BYTES as u64 + len as u64;
    }
    if runs.len() == runs.capacity() {
        let additional = runs.capacity().max(1);
        run_res.try_grow(additional * size_of::<RunSlice>())?;
        runs.reserve_exact(additional);
    }
    runs.push(RunSlice {
        start,
        end: *file_offset,
    });
    *key_arena = Vec::new();
    *entries = Vec::new();
    Ok(())
}

/// Multi-pass merge until `side.runs.len() <= max_runs` so the final join
/// opens a bounded number of run readers.
#[allow(clippy::too_many_arguments)]
fn reduce_runs(
    mut side: SideRuns,
    max_runs: usize,
    fan_in: usize,
    reader_buf: usize,
    pool: &Arc<MemoryPool>,
    policy: &Policy,
    spill_dir: &PathBuf,
    cancel: &AtomicBool,
) -> Result<SideRuns> {
    let fan_in = fan_in.max(2);
    while side.runs.len() > max_runs {
        check(cancel)?;
        let old_file = side
            .file
            .take()
            .expect("non-empty runs always have a spill file");
        let old_file = Arc::new(old_file);
        let next_file = spill_file(policy)?;
        pool.mark_spilled();
        let mut writer = BufWriter::with_capacity(reader_buf, next_file);
        let mut file_offset = 0u64;
        let next_count = side.runs.len().div_ceil(fan_in);
        let run_res = pool.reserve("disk join merged run index");
        run_res.try_grow(next_count * size_of::<RunSlice>())?;
        let mut next_runs = Vec::with_capacity(next_count);

        for chunk in side.runs.chunks(fan_in) {
            let mut stream =
                MergeStream::from_slices(old_file.clone(), chunk, reader_buf, pool, cancel)?;
            let start = file_offset;
            let mut count = 0usize;
            while let Some(key) = stream.peek_key() {
                if count % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                count += 1;
                let row = stream.current_row();
                let len = key.len() as u32;
                let mut header = [0u8; HEADER_BYTES];
                header[..4].copy_from_slice(&len.to_le_bytes());
                header[4..8].copy_from_slice(&row.to_le_bytes());
                writer
                    .write_all(&header)
                    .map_err(|e| spill_write_error(&e, spill_dir))?;
                writer
                    .write_all(key)
                    .map_err(|e| spill_write_error(&e, spill_dir))?;
                file_offset += HEADER_BYTES as u64 + len as u64;
                stream.advance(cancel)?;
            }
            next_runs.push(RunSlice {
                start,
                end: file_offset,
            });
        }
        writer
            .flush()
            .map_err(|e| spill_write_error(&e, spill_dir))?;
        let next_file = writer
            .into_inner()
            .map_err(|e| spill_write_error(&e.into_error(), spill_dir))?;
        side = SideRuns {
            file: Some(next_file),
            runs: next_runs,
            _run_res: run_res,
        };
    }
    Ok(side)
}

/// Buffered reader over one `[start, end)` sorted run inside a shared spill
/// file. Uses positional reads so all runs of a side share one file descriptor.
struct RunReader {
    file: Arc<File>,
    file_pos: u64,
    end: u64,
    buf: Vec<u8>,
    buf_pos: usize,
    buf_len: usize,
    current_key: Vec<u8>,
    key_res: MemoryReservation,
    current_row: u32,
    has_item: bool,
}

impl RunReader {
    fn new(
        file: Arc<File>,
        slice: RunSlice,
        buf_size: usize,
        pool: &Arc<MemoryPool>,
    ) -> Result<Self> {
        let mut reader = Self {
            file,
            file_pos: slice.start,
            end: slice.end,
            buf: vec![0u8; buf_size.max(MIN_IO_BUFFER)],
            buf_pos: 0,
            buf_len: 0,
            current_key: Vec::new(),
            key_res: pool.reserve("disk join merge key"),
            current_row: 0,
            has_item: false,
        };
        reader.advance()?;
        Ok(reader)
    }

    fn read_exact(&mut self, mut dst: &mut [u8]) -> Result<()> {
        while !dst.is_empty() {
            let avail = self.buf_len - self.buf_pos;
            if avail > 0 {
                let take = avail.min(dst.len());
                dst[..take].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + take]);
                self.buf_pos += take;
                dst = &mut dst[take..];
                continue;
            }
            let remaining = (self.end - self.file_pos) as usize;
            if remaining < dst.len() {
                return Err(join_io_error("unexpected end of join spill run"));
            }
            if dst.len() >= self.buf.len() {
                read_exact_at(&self.file, dst, self.file_pos).map_err(join_io_error)?;
                self.file_pos += dst.len() as u64;
                return Ok(());
            }
            let to_read = remaining.min(self.buf.len());
            read_exact_at(&self.file, &mut self.buf[..to_read], self.file_pos)
                .map_err(join_io_error)?;
            self.file_pos += to_read as u64;
            self.buf_pos = 0;
            self.buf_len = to_read;
        }
        Ok(())
    }

    fn advance(&mut self) -> Result<()> {
        let buffered = (self.buf_len - self.buf_pos) as u64;
        if self.file_pos == self.end && buffered == 0 {
            self.has_item = false;
            self.current_key.clear();
            return Ok(());
        }
        let mut header = [0u8; HEADER_BYTES];
        self.read_exact(&mut header)?;
        let key_len = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let row = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let mut key = std::mem::take(&mut self.current_key);
        if key_len > key.capacity() {
            self.key_res.try_resize(key_len)?;
            key.reserve_exact(key_len - key.len());
        }
        key.resize(key_len, 0);
        self.read_exact(&mut key)?;
        self.current_key = key;
        self.current_row = row;
        self.has_item = true;
        Ok(())
    }
}

/// Min-heap item indexing into `MergeStream::readers`, ordered by `(key, row)`.
struct HeapEntry {
    reader_idx: usize,
    key: Vec<u8>,
    row: u32,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.row == other.row && self.reader_idx == other.reader_idx
    }
}
impl Eq for HeapEntry {}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse ordering so BinaryHeap yields the smallest (key, row) first.
        other
            .key
            .cmp(&self.key)
            .then_with(|| other.row.cmp(&self.row))
            .then_with(|| other.reader_idx.cmp(&self.reader_idx))
    }
}

/// Yields `(key, row)` in ascending `(key, row)` order across one or more
/// sorted runs.
enum MergeStream {
    Single(RunReader),
    Multi {
        readers: Vec<RunReader>,
        heap: BinaryHeap<HeapEntry>,
    },
}

impl MergeStream {
    fn new(
        side: SideRuns,
        reader_buf: usize,
        pool: &Arc<MemoryPool>,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let file = Arc::new(
            side.file
                .expect("non-empty SideRuns must carry a spill file"),
        );
        Self::from_slices(file, &side.runs, reader_buf, pool, cancel)
    }

    fn from_slices(
        file: Arc<File>,
        slices: &[RunSlice],
        reader_buf: usize,
        pool: &Arc<MemoryPool>,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        check(cancel)?;
        if slices.len() == 1 {
            return Ok(Self::Single(RunReader::new(
                file, slices[0], reader_buf, pool,
            )?));
        }
        let mut readers = Vec::with_capacity(slices.len());
        let mut heap = BinaryHeap::with_capacity(slices.len());
        for (idx, &slice) in slices.iter().enumerate() {
            check(cancel)?;
            let mut reader = RunReader::new(file.clone(), slice, reader_buf, pool)?;
            if reader.has_item {
                let key = std::mem::take(&mut reader.current_key);
                let row = reader.current_row;
                heap.push(HeapEntry {
                    reader_idx: idx,
                    key,
                    row,
                });
            }
            readers.push(reader);
        }
        Ok(Self::Multi { readers, heap })
    }

    fn peek_key(&self) -> Option<&[u8]> {
        match self {
            Self::Single(r) => r.has_item.then_some(r.current_key.as_slice()),
            Self::Multi { heap, .. } => heap.peek().map(|entry| entry.key.as_slice()),
        }
    }

    fn current_row(&self) -> u32 {
        match self {
            Self::Single(r) => r.current_row,
            Self::Multi { heap, .. } => heap.peek().expect("checked with peek_key").row,
        }
    }

    fn advance(&mut self, cancel: &AtomicBool) -> Result<()> {
        match self {
            Self::Single(r) => r.advance(),
            Self::Multi { readers, heap } => {
                let Some(mut top) = heap.pop() else {
                    return Ok(());
                };
                let reader = &mut readers[top.reader_idx];
                // Recycle the popped key buffer back into the reader to avoid reallocating.
                reader.current_key = std::mem::take(&mut top.key);
                reader.advance()?;
                if reader.has_item {
                    top.key = std::mem::take(&mut reader.current_key);
                    top.row = reader.current_row;
                    heap.push(top);
                }
                let _ = cancel;
                Ok(())
            }
        }
    }
}

/// Right-side row positions sharing one equal key: kept in memory when small,
/// or spilled to a temporary file of raw little-endian `u32`s when skewed.
enum GroupList {
    InMemory(Vec<u32>),
    Spilled { file: File, count: u32 },
}

impl GroupList {
    fn len(&self) -> u32 {
        match self {
            Self::InMemory(rows) => rows.len() as u32,
            Self::Spilled { count, .. } => *count,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_group(
    stream: &mut MergeStream,
    key: &[u8],
    cap: usize,
    io_buf: usize,
    pool: &Arc<MemoryPool>,
    policy: &Policy,
    spill_dir: &PathBuf,
    cancel: &AtomicBool,
) -> Result<GroupList> {
    let mut rows = Vec::with_capacity(cap);
    let mut spilled: Option<(BufWriter<File>, u32)> = None;
    let mut seen = 0usize;
    while stream.peek_key() == Some(key) {
        if seen % LINE_CHUNK == 0 {
            check(cancel)?;
        }
        seen += 1;
        let row = stream.current_row();
        stream.advance(cancel)?;
        if let Some((writer, count)) = &mut spilled {
            writer
                .write_all(&row.to_le_bytes())
                .map_err(|e| spill_write_error(&e, spill_dir))?;
            *count += 1;
        } else if rows.len() < cap {
            rows.push(row);
        } else {
            let file = spill_file(policy)?;
            pool.mark_spilled();
            let mut writer = BufWriter::with_capacity(io_buf, file);
            for &existing in &rows {
                writer
                    .write_all(&existing.to_le_bytes())
                    .map_err(|e| spill_write_error(&e, spill_dir))?;
            }
            writer
                .write_all(&row.to_le_bytes())
                .map_err(|e| spill_write_error(&e, spill_dir))?;
            let count = (rows.len() + 1) as u32;
            rows.clear();
            rows.shrink_to_fit();
            spilled = Some((writer, count));
        }
    }
    match spilled {
        Some((mut writer, count)) => {
            writer
                .flush()
                .map_err(|e| spill_write_error(&e, spill_dir))?;
            let file = writer
                .into_inner()
                .map_err(|e| spill_write_error(&e.into_error(), spill_dir))?;
            Ok(GroupList::Spilled { file, count })
        }
        None => Ok(GroupList::InMemory(rows)),
    }
}

fn read_u32_chunk(file: &File, offset: u64, count: usize, dst: &mut Vec<u32>) -> Result<()> {
    let mut bytes = vec![0u8; count * size_of::<u32>()];
    read_exact_at(file, &mut bytes, offset).map_err(join_io_error)?;
    dst.clear();
    for chunk in bytes.chunks_exact(4) {
        dst.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    Ok(())
}

/// Collects qualified `(left, right)` pairs in memory up to `mem_cap`, then
/// spills to a delete-on-close temporary file so working memory stays bounded.
struct PairSink {
    mem_cap: usize,
    io_buf: usize,
    pairs: Vec<(u32, u32)>,
    writer: Option<BufWriter<File>>,
    file: Option<File>,
    count: usize,
}

impl PairSink {
    fn new(mem_cap: usize, io_buf: usize) -> Self {
        Self {
            mem_cap,
            io_buf: io_buf.max(MIN_IO_BUFFER),
            pairs: Vec::with_capacity(mem_cap),
            writer: None,
            file: None,
            count: 0,
        }
    }

    fn push(
        &mut self,
        left: u32,
        right: u32,
        pool: &Arc<MemoryPool>,
        policy: &Policy,
        spill_dir: &PathBuf,
    ) -> Result<()> {
        self.count += 1;
        if let Some(writer) = &mut self.writer {
            write_pair(writer, left, right, spill_dir)?;
            return Ok(());
        }
        if self.pairs.len() < self.mem_cap {
            self.pairs.push((left, right));
            return Ok(());
        }
        let file = spill_file(policy)?;
        pool.mark_spilled();
        let mut writer = BufWriter::with_capacity(self.io_buf, file);
        for &(l, r) in &self.pairs {
            write_pair(&mut writer, l, r, spill_dir)?;
        }
        write_pair(&mut writer, left, right, spill_dir)?;
        self.pairs.clear();
        self.pairs.shrink_to_fit();
        self.writer = Some(writer);
        Ok(())
    }

    fn finish(&mut self, spill_dir: &PathBuf) -> Result<()> {
        if let Some(mut writer) = self.writer.take() {
            writer
                .flush()
                .map_err(|e| spill_write_error(&e, spill_dir))?;
            self.file = Some(
                writer
                    .into_inner()
                    .map_err(|e| spill_write_error(&e.into_error(), spill_dir))?,
            );
        }
        Ok(())
    }

    fn replay_buffer_bytes(&self) -> usize {
        if self.file.is_some() {
            MIN_IO_BUFFER
        } else {
            self.pairs.capacity().saturating_mul(PAIR_BYTES)
        }
    }

    fn replay(&self, emit: &mut dyn FnMut(u32, u32), cancel: &AtomicBool) -> Result<()> {
        if let Some(file) = &self.file {
            let chunk_pairs = (MIN_IO_BUFFER / PAIR_BYTES).max(1);
            let mut buf = vec![0u8; chunk_pairs * PAIR_BYTES];
            let mut offset = 0u64;
            let mut remaining = self.count;
            let mut emitted = 0usize;
            while remaining > 0 {
                if emitted % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                let take = remaining.min(chunk_pairs);
                let byte_len = take * PAIR_BYTES;
                read_exact_at(file, &mut buf[..byte_len], offset).map_err(join_io_error)?;
                offset += byte_len as u64;
                remaining -= take;
                for raw in buf[..byte_len].chunks_exact(PAIR_BYTES) {
                    let l = u32::from_le_bytes(raw[..4].try_into().unwrap());
                    let r = u32::from_le_bytes(raw[4..8].try_into().unwrap());
                    emit(l, r);
                    emitted += 1;
                }
            }
        } else {
            for (idx, &(l, r)) in self.pairs.iter().enumerate() {
                if idx % LINE_CHUNK == 0 {
                    check(cancel)?;
                }
                emit(l, r);
            }
        }
        Ok(())
    }
}

fn write_pair(
    writer: &mut BufWriter<File>,
    left: u32,
    right: u32,
    spill_dir: &PathBuf,
) -> Result<()> {
    let mut raw = [0u8; PAIR_BYTES];
    raw[..4].copy_from_slice(&left.to_le_bytes());
    raw[4..8].copy_from_slice(&right.to_le_bytes());
    writer
        .write_all(&raw)
        .map_err(|e| spill_write_error(&e, spill_dir))
}

fn join_io_error(e: impl std::fmt::Display) -> Error {
    Error::new(
        "RESOURCE_LIMIT",
        Phase::Execution,
        format!("temporary file for disk-backed lookup join: {e}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key_index::KeyIndex;
    use crate::held::{HeldRows, HeldView};
    use std::collections::BTreeMap;

    fn test_policy(
        engine_bytes: usize,
        candidate_pairs: usize,
        spill_dir: Option<PathBuf>,
    ) -> Policy {
        let mut policy: Policy = serde_json::from_value(serde_json::json!({
            "allowed_read_roots": [],
            "allowed_output_roots": spill_dir.as_ref().map(|p| vec![p.clone()]).unwrap_or_default(),
        }))
        .unwrap();
        policy.limits.engine_bytes = engine_bytes;
        policy.limits.candidate_pairs = candidate_pairs;
        policy.spill_directory = spill_dir;
        policy
    }

    fn make_rows(
        count: usize,
        make_fields: impl Fn(usize) -> BTreeMap<String, Value>,
    ) -> HeldView<'static> {
        let rows = (0..count)
            .map(|i| Row {
                fields: make_fields(i).into(),
                raw: Default::default(),
                reference: SourceReference {
                    source: "s".into(),
                    binding: "b".into(),
                    fingerprint: "f".into(),
                    location: format!("record:{i}"),
                },
            })
            .collect();
        HeldView::Owned(HeldRows::Whole(rows))
    }

    fn reference_join(sides: &Sides<'_>) -> (Vec<Vec<u32>>, Vec<u32>) {
        let cancel = AtomicBool::new(false);
        let index = KeyIndex::build_unlimited(sides, &cancel);
        let mut found = Vec::with_capacity(sides.left.len());
        let mut equal_keys = Vec::with_capacity(sides.left.len());
        for i in 0..sides.left.len() {
            let equal = index.equal(sides, i).unwrap().unwrap_or_default();
            equal_keys.push(equal.len() as u32);
            let mut list = Vec::new();
            for &r in equal {
                if qualified(sides.rel, sides.left.at(i), sides.right.at(r as usize)).unwrap() {
                    list.push(r);
                }
            }
            found.push(list);
        }
        (found, equal_keys)
    }

    #[test]
    fn multi_run_external_merge_matches_key_index_with_dates_and_wide_decimals() {
        let dir = tempfile::tempdir().unwrap();
        let spill_dir = dir.path().canonicalize().unwrap();
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "rate",
            "from": "lines",
            "to": "rates",
            "from_keys": ["code", "amt"],
            "to_keys": ["code", "amt"],
            "cardinality": "many_to_one",
            "validity": {"date": "dt", "valid_from": "start", "valid_to": "end"},
            "range_keys": [{"value": "weight", "lower": "lo", "upper": "hi", "bounds": "half_open"}]
        }))
        .unwrap();

        let left = make_rows(450, |i| {
            let mut m = BTreeMap::new();
            m.insert(
                "code".into(),
                if i % 13 == 0 {
                    Value::Null
                } else {
                    Value::String {
                        value: format!("K{:03}-{}", (i * 37) % 41, "x".repeat(40)).into(),
                    }
                },
            );
            m.insert(
                "amt".into(),
                Value::Decimal {
                    value: ["1.5", "1.50", "-0.0", "0.00"][i % 4].into(),
                },
            );
            m.insert(
                "dt".into(),
                Value::Date {
                    value: format!("2026-{:02}-15", (i % 6) + 1).into(),
                },
            );
            // Exercise range comparisons at the declared 38-digit precision.
            m.insert(
                "weight".into(),
                Value::Decimal {
                    value: format!("{}.{:020}", "123456789012345678", (i % 5) * 10).into(),
                },
            );
            m
        });
        let right = make_rows(380, |i| {
            let mut m = BTreeMap::new();
            m.insert(
                "code".into(),
                Value::String {
                    value: format!("K{:03}-{}", (i * 19) % 41, "x".repeat(40)).into(),
                },
            );
            m.insert(
                "amt".into(),
                Value::Decimal {
                    value: ["1.500", "0"][i % 2].into(),
                },
            );
            m.insert(
                "start".into(),
                Value::Date {
                    value: format!("2026-{:02}-01", (i % 4) + 1).into(),
                },
            );
            m.insert(
                "end".into(),
                if i % 3 == 0 {
                    Value::Null
                } else {
                    Value::Date {
                        value: format!("2026-{:02}-01", (i % 4) + 3).into(),
                    }
                },
            );
            m.insert(
                "lo".into(),
                Value::Decimal {
                    value: format!("{}.{:020}", "123456789012345678", 10).into(),
                },
            );
            m.insert(
                "hi".into(),
                if i % 5 == 0 {
                    Value::Null
                } else {
                    Value::Decimal {
                        value: format!("{}.{:020}", "123456789012345678", 40).into(),
                    }
                },
            );
            m
        });

        let sides = Sides::new(
            &rel,
            (&left, &right),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let (expected_matches, expected_counts) = reference_join(&sides);

        // Tight budget (24 KiB) forces multiple sorted runs, multi-pass merge,
        // and pair spilling while keeping peak reservation <= engine_bytes.
        let policy = test_policy(24 * 1024, 1_000_000, Some(spill_dir.clone()));
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let (found, equal_keys, total) = join(&sides, 1_000_000, &policy, &control).unwrap();

        let actual: Vec<Vec<u32>> = found.iter().map(|s| s.to_vec()).collect();
        assert_eq!(actual, expected_matches);
        assert_eq!(equal_keys, expected_counts);
        assert_eq!(total, found.total());
        assert!(control.memory_pool().spilled());
        assert!(control.memory_pool().peak_reserved() <= policy.limits.engine_bytes);
        // Unlinked/delete-on-close spill files leave the spill directory empty.
        assert_eq!(std::fs::read_dir(&spill_dir).unwrap().count(), 0);
    }

    #[test]
    fn skewed_single_key_spills_group_and_preserves_ascending_source_order() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "hot",
            "from": "a",
            "to": "b",
            "from_keys": ["k"],
            "to_keys": ["k"],
            "cardinality": "many_to_one"
        }))
        .unwrap();
        // The 2,500 right rows exceed the 2,048-row group buffer.
        let left = make_rows(10, |_| {
            BTreeMap::from([(
                "k".into(),
                Value::String {
                    value: "same".into(),
                },
            )])
        });
        let right = make_rows(2500, |_| {
            BTreeMap::from([(
                "k".into(),
                Value::String {
                    value: "same".into(),
                },
            )])
        });
        let sides = Sides::new(
            &rel,
            (&left, &right),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );
        let policy = test_policy(128 * 1024, 1_000_000, None);
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let (found, equal_keys, total) = join(&sides, 1_000_000, &policy, &control).unwrap();
        assert_eq!(total, 25_000);
        assert_eq!(equal_keys, vec![2500; 10]);
        let expected_right: Vec<u32> = (0..2500).collect();
        for l in 0..10 {
            assert_eq!(&found[l], expected_right.as_slice());
        }
        assert!(control.memory_pool().peak_reserved() <= policy.limits.engine_bytes);
    }

    #[test]
    fn enforces_candidate_pairs_and_cancellation() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r",
            "from": "a",
            "to": "b",
            "from_keys": ["k"],
            "to_keys": ["k"],
            "cardinality": "many_to_one"
        }))
        .unwrap();
        let left = make_rows(20, |_| {
            BTreeMap::from([(
                "k".into(),
                Value::String {
                    value: "hot".into(),
                },
            )])
        });
        let right = make_rows(20, |_| {
            BTreeMap::from([(
                "k".into(),
                Value::String {
                    value: "hot".into(),
                },
            )])
        });
        let sides = Sides::new(
            &rel,
            (&left, &right),
            BTreeMap::new(),
            BTreeMap::new(),
            false,
        );

        let policy = test_policy(64 * 1024, 15, None);
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let err = join(&sides, 15, &policy, &control)
            .err()
            .expect("must fail over candidate_pairs");
        assert_eq!(err.code, "RESOURCE_LIMIT");
        assert_eq!(err.subject.as_deref(), Some("relationship:r"));

        let cancelled = AtomicBool::new(true);
        let control = RunControl::new(&cancelled, &policy);
        let err = join(&sides, 1_000_000, &policy, &control)
            .err()
            .expect("must fail when cancelled");
        assert_eq!(err.code, "CANCELLED");
    }
}
