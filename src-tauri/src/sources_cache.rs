//! Anonymous temporary payloads. All open readers pin their bytes in the disk budget.
use super::{bad, cache, TEMP_LIMIT, TEMP_TOTAL};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

static USED: AtomicU64 = AtomicU64::new(0);
const SPACE_RESERVE: u64 = 512 * 1024 * 1024;
const WRITE_BLOCK: usize = 512 * 1024;
const SPACE_PROBE_STEP: u64 = 64 * 1024 * 1024;
pub(super) struct Payload {
    file: File,
    pending: Vec<u8>,
    reserved: u64,
    size: u64,
    next_probe: u64,
}
impl Payload {
    pub(super) fn new() -> io::Result<Self> {
        Ok(Self {
            file: tempfile::tempfile()?,
            pending: Vec::new(),
            reserved: 0,
            size: 0,
            next_probe: 0,
        })
    }
    pub(super) fn append(&mut self, b: &[u8]) -> io::Result<()> {
        let size = self.size + b.len() as u64;
        if size > TEMP_LIMIT {
            return Err(bad("归档缓存单项超过上限"));
        }
        if size >= self.next_probe {
            if fs2::available_space(std::env::temp_dir())? < SPACE_RESERVE + b.len() as u64 {
                return Err(bad("临时磁盘空间不足"));
            }
            self.next_probe = size.saturating_add(SPACE_PROBE_STEP);
        }
        if self.reserved < size {
            let next = size.div_ceil(65536) * 65536;
            let delta = next - self.reserved;
            let mut c = cache();
            while USED.load(Ordering::Relaxed) + delta > TEMP_TOTAL {
                let i = c
                    .entries
                    .iter()
                    .position(|x| Arc::strong_count(&x.1) == 1)
                    .ok_or_else(|| bad("临时缓存已满"))?;
                c.entries.remove(i);
            }
            USED.fetch_add(delta, Ordering::Relaxed);
            self.reserved = next;
        }
        let mut rest = b;
        if !self.pending.is_empty() {
            let add = rest.len().min(WRITE_BLOCK - self.pending.len());
            self.pending.extend_from_slice(&rest[..add]);
            rest = &rest[add..];
            if self.pending.len() == WRITE_BLOCK {
                self.file.write_all(&self.pending)?;
                self.pending.clear();
            }
        }
        let full = rest.len() / WRITE_BLOCK * WRITE_BLOCK;
        if full > 0 {
            self.file.write_all(&rest[..full])?;
        }
        self.pending.extend_from_slice(&rest[full..]);
        self.size = size;
        Ok(())
    }
    pub(super) fn finish(mut self) -> io::Result<Self> {
        self.file.write_all(&std::mem::take(&mut self.pending))?;
        self.file.flush()?;
        Ok(self)
    }
}
impl Drop for Payload {
    fn drop(&mut self) {
        USED.fetch_sub(self.reserved, Ordering::Relaxed);
    }
}
pub(super) enum Input {
    Disk(File),
    Temp { file: Arc<Payload>, pos: u64 },
}
impl Input {
    pub(super) fn temp(file: Arc<Payload>) -> Self {
        Self::Temp { file, pos: 0 }
    }
}
impl Read for Input {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Disk(f) => f.read(b),
            Self::Temp { file, pos } => {
                #[cfg(unix)]
                let n = std::os::unix::fs::FileExt::read_at(&file.file, b, *pos)?;
                #[cfg(windows)]
                let n = std::os::windows::fs::FileExt::seek_read(&file.file, b, *pos)?;
                *pos += n as u64;
                Ok(n)
            }
        }
    }
}
impl Seek for Input {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Disk(f) => f.seek(to),
            Self::Temp { file, pos } => {
                *pos = match to {
                    SeekFrom::Start(n) => Some(n),
                    SeekFrom::Current(delta) => pos.checked_add_signed(delta),
                    SeekFrom::End(delta) => file.size.checked_add_signed(delta),
                }
                .ok_or_else(|| bad("无效的文件偏移"))?;
                Ok(*pos)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_capture_writes_are_coalesced_and_tail_is_flushed() {
        let mut payload = Payload::new().unwrap();
        let chunk = [b'x'; 8192];
        for _ in 0..63 {
            payload.append(&chunk).unwrap();
        }
        assert_eq!(payload.file.metadata().unwrap().len(), 0);
        payload.append(&chunk).unwrap();
        payload.append(b"tail").unwrap();
        assert_eq!(payload.file.metadata().unwrap().len(), 512 * 1024);
        let payload = Arc::new(payload.finish().unwrap());
        let mut reader = Input::temp(payload);
        reader.seek(SeekFrom::End(-4)).unwrap();
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"tail");
    }
}
