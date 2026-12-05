//! Filesystem and archive readers shared by search and preview.
use serde::Serialize;
use std::{io, path::PathBuf, sync::atomic::AtomicBool};

#[derive(Clone, Debug, Serialize)]
pub struct SourceNode {
    pub key: String,
    pub label: String,
    pub kind: String,
    pub size: i64,
    pub children: Option<Vec<SourceNode>>,
    #[serde(skip)]
    root: PathBuf,
    #[serde(skip)]
    member_path: Option<String>,
    #[serde(skip)]
    chain: Vec<Step>,
    #[serde(skip)]
    archive_stamp: (u64, Option<SystemTime>),
    #[serde(skip)]
    identity: Vec<Arc<[u8]>>,
    #[serde(skip)]
    replacement: Option<Arc<Mutex<Option<Replacement>>>>,
}

impl SourceNode {
    pub fn disk_path(&self) -> &Path {
        &self.root
    }
    pub fn display_path(&self) -> String {
        let raw = self.root.to_string_lossy();
        let path = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|unc| format!(r"\\{unc}"))
            .unwrap_or_else(|| raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned());
        match &self.member_path {
            Some(member) => format!("{path} | {member}"),
            None => path,
        }
    }
}
use encoding_rs::{Encoding, BIG5, GB18030, UTF_16BE, UTF_16LE, UTF_8};
use flate2::read::MultiGzDecoder;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{atomic::Ordering, Arc, Mutex, OnceLock},
    time::SystemTime,
};
#[path = "sources_cache.rs"]
mod payloads;
use payloads::{Input, Payload};

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
enum Step {
    Zip(usize),
    Tar(u64, u64),
    Gunzip,
}
#[derive(Hash, Eq, PartialEq, Clone)]
struct Key(PathBuf, u64, Option<SystemTime>, Vec<Step>);
#[derive(Debug)]
struct Replacement {
    stamp: (u64, Option<SystemTime>),
    leaves: HashMap<Vec<Arc<[u8]>>, Vec<Step>>,
}
fn disk_stamp(path: &Path) -> io::Result<(u64, Option<SystemTime>)> {
    let meta = fs::metadata(path)?;
    Ok((meta.len(), meta.modified().ok()))
}
// Sibling readers share one rebuilt directory, retaining only the current replacement.
fn read_version(node: &SourceNode, cancel: &AtomicBool) -> io::Result<Key> {
    let stamp = disk_stamp(&node.root)?;
    if node.chain.is_empty() || stamp == node.archive_stamp {
        return Ok(Key(node.root.clone(), stamp.0, stamp.1, node.chain.clone()));
    }
    let shared = node
        .replacement
        .as_ref()
        .ok_or_else(|| bad("归档成员名称不唯一，请重新添加"))?;
    let mut current = shared.lock().unwrap_or_else(|e| e.into_inner());
    check(cancel)?;
    if current.as_ref().map(|r| r.stamp) != Some(stamp) {
        if !fs::metadata(&node.root)?.is_file() {
            return Err(bad("归档文件已被替换"));
        }
        let root = from_path(&node.root, cancel)?;
        if root.archive_stamp != stamp || disk_stamp(&node.root)? != stamp {
            return Err(bad("读取期间文件发生变化，请重新搜索"));
        }
        let mut leaves = HashMap::new();
        let mut pending = vec![root];
        while let Some(member) = pending.pop() {
            check(cancel)?;
            if let Some(children) = member.children {
                pending.extend(children);
            } else if member.replacement.is_some() {
                leaves.insert(member.identity, member.chain);
            }
        }
        *current = Some(Replacement { stamp, leaves });
    }
    let chain = current
        .as_ref()
        .and_then(|r| r.leaves.get(&node.identity))
        .ok_or_else(|| bad("归档成员已删除、更名或名称不唯一"))?;
    Ok(Key(node.root.clone(), stamp.0, stamp.1, chain.clone()))
}
fn version(node: &SourceNode) -> io::Result<Key> {
    let meta = fs::metadata(&node.root)?;
    if !node.chain.is_empty() && node.archive_stamp != (meta.len(), meta.modified().ok()) {
        return Err(bad("归档已改变，请重新添加以更新成员索引"));
    }
    Ok(Key(
        node.root.clone(),
        meta.len(),
        meta.modified().ok(),
        node.chain.clone(),
    ))
}
const TEMP_LIMIT: u64 = 2 << 30;
const TEMP_TOTAL: u64 = 8 << 30;
const NEST_LIMIT: u64 = 256 << 20;
const INDEX_STEP: usize = 512;
#[derive(Default)]
struct Cache {
    entries: VecDeque<(Key, Arc<Payload>)>,
    indexes: HashMap<(Key, String), Vec<(usize, u64)>>,
}
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
pub fn clear_cache() {
    *cache() = Cache::default();
}
fn cached(k: &Key) -> Option<Arc<Payload>> {
    let mut c = cache();
    let i = c.entries.iter().position(|x| &x.0 == k)?;
    let e = c.entries.remove(i)?;
    let f = e.1.clone();
    c.entries.push_back(e);
    Some(f)
}
fn store(k: Key, tmp: Payload) -> io::Result<Arc<Payload>> {
    let tmp = tmp.finish()?;
    let mut c = cache();
    if let Some((_, f)) = c.entries.iter().find(|(key, _)| key == &k) {
        return Ok(f.clone());
    }
    if c.entries.len() >= 128 {
        c.entries.pop_front();
    }
    let file = Arc::new(tmp);
    c.entries.push_back((k, file.clone()));
    Ok(file)
}
fn check(c: &AtomicBool) -> io::Result<()> {
    if c.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "已取消"))
    } else {
        Ok(())
    }
}
fn bad(s: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.to_string())
}
fn kind(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.ends_with(".tar.gz") || n.ends_with(".tgz") {
        "tgz"
    } else if n.ends_with(".tar") {
        "tar"
    } else if n.ends_with(".gz") {
        "gz"
    } else if [
        "zip", "xlsx", "xlsm", "xltx", "xltm", "docx", "docm", "dotx", "dotm", "pptx", "pptm",
        "potx", "potm", "jar", "war", "apk", "epub", "odt", "ods", "odp", "vsdx",
    ]
    .contains(&n.rsplit('.').next().unwrap_or(""))
    {
        "zip"
    } else {
        "file"
    }
}
fn name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        s.into()
    } else {
        GB18030.decode_without_bom_handling(raw).0.into_owned()
    }
}
fn child(
    p: &SourceNode,
    step: Step,
    id: String,
    label: String,
    raw: &[u8],
    size: i64,
) -> SourceNode {
    let mut chain = p.chain.clone();
    chain.push(step);
    let mut identity = p.identity.clone();
    identity.push(Arc::from(raw));
    SourceNode {
        key: format!("{}|{}", p.key, id),
        kind: kind(&label).into(),
        member_path: Some(match &p.member_path {
            Some(path) => format!("{path} | {label}"),
            None => label.clone(),
        }),
        label,
        size,
        children: None,
        root: p.root.clone(),
        archive_stamp: p.archive_stamp,
        identity,
        replacement: p.replacement.clone(),
        chain,
    }
}
fn from_path(path: &Path, c: &AtomicBool) -> io::Result<SourceNode> {
    check(c)?;
    let meta = fs::metadata(path)?;
    let label = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let k = if meta.is_dir() { "dir" } else { kind(&label) };
    let mut n = SourceNode {
        key: format!(
            "{}:{}",
            if k == "file" {
                "f"
            } else if k == "dir" {
                "d"
            } else {
                k
            },
            path.to_string_lossy()
        ),
        label,
        kind: k.into(),
        size: if meta.is_dir() { -1 } else { meta.len() as i64 },
        children: None,
        root: path.into(),
        member_path: None,
        identity: Vec::new(),
        replacement: (k != "file" && k != "dir").then(|| Arc::new(Mutex::new(None))),
        archive_stamp: (meta.len(), meta.modified().ok()),
        chain: vec![],
    };
    if meta.is_dir() {
        let mut entries = vec![];
        for e in fs::read_dir(path)? {
            check(c)?;
            let e = e?;
            let t = e.file_type()?;
            if t.is_file() || t.is_dir() {
                entries.push((
                    !t.is_dir(),
                    e.file_name().to_string_lossy().to_lowercase(),
                    e.path(),
                ));
            }
        }
        entries.sort();
        let mut kids = vec![];
        for (_, _, p) in entries {
            match from_path(&p, c) {
                Ok(v) => kids.push(v),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(_) => {}
            }
        }
        n.children = Some(kids);
    } else {
        expand(&mut n, c)?;
    }
    Ok(n)
}
pub fn build_tree(paths: &[String], cancel: &AtomicBool) -> io::Result<Vec<SourceNode>> {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for p in paths {
        let p = fs::canonicalize(p)?;
        if seen.insert(p.clone()) {
            out.push(from_path(&p, cancel)?);
        }
    }
    Ok(out)
}
fn expand(n: &mut SourceNode, c: &AtomicBool) -> io::Result<()> {
    if n.kind == "file" {
        return Ok(());
    }
    n.children = Some(vec![]);
    if n.chain.len() >= 24 || (!n.chain.is_empty() && n.size > NEST_LIMIT as i64) {
        return Ok(());
    }
    check(c)?;
    let mut kids = vec![];
    let k = version(n)?;
    let listed: io::Result<()> = (|| {
        match n.kind.as_str() {
            "gz" => {
                let label = n
                    .label
                    .get(..n.label.len() - 3)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("data")
                    .to_owned();
                kids.push(child(n, Step::Gunzip, "gz".into(), label, &[], -1));
            }
            "zip" => {
                let mut z = zip::ZipArchive::new(seekable(&k, c, NEST_LIMIT)?).map_err(bad)?;
                for i in 0..z.len() {
                    check(c)?;
                    let m = z.by_index_raw(i).map_err(bad)?;
                    if !m.is_dir() {
                        kids.push(child(
                            n,
                            Step::Zip(i),
                            format!("z{i}"),
                            name(m.name_raw()),
                            m.name_raw(),
                            m.size() as i64,
                        ));
                    }
                }
            }
            "tar" | "tgz" => {
                let mut k = k;
                if n.kind == "tgz" {
                    k.3.push(Step::Gunzip);
                }
                if let Some(mut file) = backing(&k)? {
                    let mut archive = tar::Archive::new(&mut file);
                    tar_children(archive.entries_with_seek()?, n, &k, c, &mut kids)?;
                } else {
                    each_reader(&k, c, &mut |r| {
                        let mut archive = tar::Archive::new(&mut *r);
                        tar_children(archive.entries()?, n, &k, c, &mut kids)?;
                        // tar stops at the end marker. Finish the decompressor to validate the
                        // trailer and allow other members to seek in the shared cached tar.
                        io::copy(r, &mut io::sink())?;
                        Ok(())
                    })?;
                }
            }
            _ => {}
        }
        Ok(())
    })();
    check(c)?;
    if let Err(e) = listed {
        if e.kind() == io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for kid in &kids {
        let raw = kid.identity.last().unwrap();
        if !seen.insert(raw) {
            duplicates.insert(raw.clone());
        }
    }
    for kid in &mut kids {
        if duplicates.contains(kid.identity.last().unwrap()) {
            kid.replacement = None;
        }
        expand(kid, c)?;
    }
    n.children = Some(kids);
    Ok(())
}

fn tar_children<R: Read>(
    entries: tar::Entries<'_, R>,
    node: &SourceNode,
    key: &Key,
    cancel: &AtomicBool,
    kids: &mut Vec<SourceNode>,
) -> io::Result<()> {
    for entry in entries {
        check(cancel)?;
        let m = entry?;
        if m.header().entry_type().is_file() {
            let off = m.raw_file_position();
            let step = Step::Tar(off, m.size());
            let mut kid = child(
                node,
                step.clone(),
                format!("t{off}"),
                name(&m.path_bytes()),
                &m.path_bytes(),
                m.size() as i64,
            );
            kid.chain = key.3.clone();
            kid.chain.push(step);
            kids.push(kid);
        }
    }
    Ok(())
}
fn backing(k: &Key) -> io::Result<Option<Input>> {
    if k.3.is_empty() {
        Ok(Some(Input::Disk(File::open(&k.0)?)))
    } else {
        Ok(cached(k).map(Input::temp))
    }
}
// A regular member in an uncompressed or cached tar can share the tar's backing file.
// Member-relative offsets keep the line checkpoints independent of archive layout.
fn leaf_range(k: &Key) -> io::Result<Option<(Input, u64, u64)>> {
    if let Some(file) = backing(k)? {
        return Ok(Some((file, 0, u64::MAX)));
    }
    let mut ancestor = k.clone();
    let mut base = 0u64;
    let mut size = u64::MAX;
    while let Some(Step::Tar(off, len)) = ancestor.3.pop() {
        if base > len {
            return Err(bad("归档偏移无效"));
        }
        size = size.min(len - base);
        base = base.checked_add(off).ok_or_else(|| bad("归档偏移溢出"))?;
        if let Some(file) = backing(&ancestor)? {
            return Ok(Some((file, base, size)));
        }
    }
    Ok(None)
}
// Capture successful, fully consumed streams. A partial preview never installs an incomplete file.
struct Capture<'a> {
    source: &'a mut dyn Read,
    file: Option<Payload>,
    len: u64,
    eof: bool,
    cancel: &'a AtomicBool,
}
impl Read for Capture<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("已取消"));
        }
        let n = self.source.read(b)?;
        if !b.is_empty() && n == 0 {
            self.eof = true;
        }
        self.len += n as u64;
        if let Some(f) = &mut self.file {
            if self.len > TEMP_LIMIT || f.append(&b[..n]).is_err() {
                self.file = None;
            }
        }
        Ok(n)
    }
}
fn capture(
    k: &Key,
    r: &mut dyn Read,
    c: &AtomicBool,
    f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    let mut reader = Capture {
        source: r,
        file: Payload::new().ok(),
        len: 0,
        eof: false,
        cancel: c,
    };
    f(&mut reader)?;
    if reader.eof {
        if let Some(tmp) = reader.file {
            // Optional capture may fail for lack of temporary storage.
            let _ = store(k.clone(), tmp);
        }
    }
    Ok(())
}
fn seekable(k: &Key, c: &AtomicBool, limit: u64) -> io::Result<Input> {
    if k.3.is_empty() {
        return File::open(&k.0).map(Input::Disk);
    }
    if let Some(f) = cached(k) {
        return Ok(Input::temp(f));
    }
    let mut tmp = Payload::new()?;
    let mut buf = [0; 65536];
    let mut n = 0;
    each_raw(k, c, &mut |r| {
        loop {
            check(c)?;
            let got = r.read(&mut buf)?;
            if got == 0 {
                break;
            }
            n += got as u64;
            if n > limit {
                return Err(bad("嵌套归档超过大小上限"));
            }
            tmp.append(&buf[..got])?;
        }
        Ok(())
    })?;
    Ok(Input::temp(store(k.clone(), tmp)?))
}
fn each_reader(
    k: &Key,
    c: &AtomicBool,
    f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    check(c)?;
    // A tar member may already be a random-access slice of the original or cached tar.
    // Stream that slice directly (including into gzip), without a second temp payload.
    if let Some((mut file, base, size)) = leaf_range(k)? {
        if base != 0 {
            file.seek(SeekFrom::Start(base))?;
        }
        return f(&mut file.take(size));
    }
    each_raw(k, c, &mut |r| capture(k, r, c, f))
}
// A gzip log can be scanned directly. Its enclosing archive still uses each_reader for
// reusable, seekable container data. A later preview replays just this gzip member.
fn each_leaf_reader(
    k: &Key,
    c: &AtomicBool,
    f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    if matches!(k.3.last(), Some(Step::Gunzip)) {
        each_raw(k, c, f)
    } else {
        each_reader(k, c, f)
    }
}
fn each_raw(
    k: &Key,
    c: &AtomicBool,
    f: &mut dyn FnMut(&mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    check(c)?;
    let mut parent = k.clone();
    let Some(step) = parent.3.pop() else {
        return f(&mut File::open(&k.0)?);
    };
    match step {
        Step::Gunzip => each_reader(&parent, c, &mut |r| f(&mut MultiGzDecoder::new(r))),
        Step::Zip(i) => {
            let mut z = zip::ZipArchive::new(seekable(&parent, c, NEST_LIMIT)?).map_err(bad)?;
            let mut m = z.by_index(i).map_err(bad)?;
            f(&mut m)
        }
        Step::Tar(pos, n) => {
            if parent.3.is_empty() || cached(&parent).is_some() {
                let mut p = seekable(&parent, c, TEMP_LIMIT)?;
                p.seek(SeekFrom::Start(pos))?;
                f(&mut p.take(n))
            } else {
                each_reader(&parent, c, &mut |r| {
                    skip(r, pos, c)?;
                    f(&mut r.take(n))
                })
            }
        }
    }
}
fn skip(r: &mut dyn Read, mut n: u64, c: &AtomicBool) -> io::Result<()> {
    let mut b = [0; 65536];
    while n > 0 {
        check(c)?;
        let size = n.min(b.len() as u64) as usize;
        r.read_exact(&mut b[..size])?;
        n -= size as u64;
    }
    Ok(())
}
#[derive(Clone, Copy)]
enum Codec {
    Standard(&'static Encoding),
    Utf32(bool),
    Latin,
    Binary,
}
impl Codec {
    fn width(self) -> usize {
        match self {
            Self::Utf32(_) => 4,
            Self::Standard(e) if e == UTF_16LE || e == UTF_16BE => 2,
            _ => 1,
        }
    }
    fn decode(self, b: &[u8]) -> Cow<'_, str> {
        match self {
            Self::Standard(enc) => enc.decode_without_bom_handling(b).0,
            Self::Binary => Cow::Borrowed(""),
            Self::Latin => Cow::Owned(b.iter().map(|&b| char::from(b)).collect()),
            Self::Utf32(le) => Cow::Owned(
                b.chunks(4)
                    .map(|s| {
                        s.try_into()
                            .ok()
                            .and_then(|a| {
                                char::from_u32(if le {
                                    u32::from_le_bytes(a)
                                } else {
                                    u32::from_be_bytes(a)
                                })
                            })
                            .unwrap_or('\u{fffd}')
                    })
                    .collect(),
            ),
        }
    }
    fn marker(self, s: &[u8]) -> u8 {
        let i = match self {
            Self::Utf32(false) => 3,
            Self::Standard(e) if e == UTF_16BE => 1,
            _ => 0,
        };
        if s.iter().enumerate().all(|(j, &b)| j == i || b == 0) {
            s[i]
        } else {
            0
        }
    }
}
fn codec(b: &[u8], label: Option<&str>) -> io::Result<(Codec, usize)> {
    let l = label
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");
    let auto = matches!(l.as_str(), "" | "auto" | "自动" | "自动检测");
    for (bom, tag, codec) in [
        (&[255, 254, 0, 0][..], "utf-32le", Codec::Utf32(true)),
        (&[0, 0, 254, 255], "utf-32be", Codec::Utf32(false)),
        (&[239, 187, 191], "utf-8", Codec::Standard(UTF_8)),
        (&[255, 254], "utf-16le", Codec::Standard(UTF_16LE)),
        (&[254, 255], "utf-16be", Codec::Standard(UTF_16BE)),
    ] {
        if b.starts_with(bom)
            && (auto
                || l == tag
                || l.replace('-', "") == tag.replace('-', "")
                || (l == "utf-8-sig" && tag == "utf-8")
                || (l == "utf-16" && tag.starts_with("utf-16"))
                || (l == "utf-32" && tag.starts_with("utf-32")))
        {
            return Ok((codec, bom.len()));
        }
    }
    if !auto {
        return Ok((
            match l.replace('-', "").as_str() {
                "utf32" | "utf32le" => Codec::Utf32(true),
                "utf32be" => Codec::Utf32(false),
                "utf16" | "utf16le" => Codec::Standard(UTF_16LE),
                "utf16be" => Codec::Standard(UTF_16BE),
                "utf8sig" => Codec::Standard(UTF_8),
                "latin1" => Codec::Latin,
                _ => Codec::Standard(
                    Encoding::for_label(l.as_bytes())
                        .ok_or_else(|| bad(format!("未知编码 {l}")))?,
                ),
            },
            0,
        ));
    }
    if b.len() >= 4 {
        let zeros = |i: usize, w: usize| b[i..].iter().step_by(w).filter(|&&x| x == 0).count();
        let a = zeros(0, 4);
        let d = zeros(3, 4);
        let q = b.len() / 4;
        if q >= 2
            && zeros(1, 4) * 10 > q * 8
            && zeros(2, 4) * 10 > q * 8
            && (a * 10 > q * 8 || d * 10 > q * 8)
        {
            return Ok((Codec::Utf32(d > a), 0));
        }
        let even = zeros(0, 2);
        let odd = zeros(1, 2);
        if (even + odd) * 100 > b.len() * 15 && even.max(odd) > 2 * even.min(odd) {
            return Ok((
                Codec::Standard(if even > odd { UTF_16BE } else { UTF_16LE }),
                0,
            ));
        }
    }
    if b.contains(&0) {
        return Ok((Codec::Binary, 0));
    }
    for e in [UTF_8, encoding_rs::GBK, GB18030, BIG5] {
        let mut d = e.new_decoder_without_bom_handling();
        let mut text = String::with_capacity(b.len() * 4 + 16);
        let (status, _) = d.decode_to_string_without_replacement(b, &mut text, false);
        if matches!(status, encoding_rs::DecoderResult::InputEmpty) {
            return Ok((Codec::Standard(e), 0));
        }
    }
    Ok((Codec::Latin, 0))
}
struct Scan<'a> {
    key: &'a Key,
    encoding: &'a str,
    start: usize,
    cancel: &'a AtomicBool,
}
impl Scan<'_> {
    fn remember(&self, number: usize, off: u64) {
        let mut c = cache();
        if c.indexes.len() >= 128
            && !c
                .indexes
                .contains_key(&(self.key.clone(), self.encoding.into()))
        {
            if let Some(old) = c.indexes.keys().next().cloned() {
                c.indexes.remove(&old);
            }
        }
        let entries = c
            .indexes
            .entry((self.key.clone(), self.encoding.into()))
            .or_default();
        if entries.len() < 65_536 && entries.last().is_none_or(|x| x.0 < number) {
            entries.push((number, off));
        }
    }
}
fn scan(
    r: &mut dyn Read,
    source: &Scan<'_>,
    enc: Codec,
    position: (usize, u64),
    may_match: &impl Fn(&[u8]) -> bool,
    visit: &mut impl FnMut(usize, &str) -> bool,
) -> io::Result<()> {
    let (mut number, mut offset) = position;
    if matches!(enc, Codec::Binary) {
        return Ok(());
    }
    let matches_raw = |b: &[u8]| !matches!(enc,Codec::Standard(e) if e==UTF_8) || may_match(b);
    let width = enc.width();
    let mut buf = [0u8; 65536];
    let mut carry = 0;
    let mut line = Vec::new();
    let mut after_cr = false;
    let mut line_start = offset;
    let mut indexed_through = number;
    let mut emit = |number: usize, off: u64, bytes: &[u8], candidate: bool| {
        if number > 1 && (number - 1).is_multiple_of(INDEX_STEP) {
            source.remember(number, off);
        }
        number < source.start || !candidate || visit(number, &enc.decode(bytes))
    };
    loop {
        check(source.cancel)?;
        let n = r.read(&mut buf[carry..])?;
        if n == 0 {
            line.extend_from_slice(&buf[..carry]);
            if !line.is_empty() {
                emit(number, line_start, &line, matches_raw(&line));
            }
            return Ok(());
        }
        let total = carry + n;
        let aligned = total - total % width;
        let chunk_candidate = matches_raw(&buf[..aligned]);
        // A UTF-8 block rejected by the conservative byte matcher has no matching
        // complete interior line. Only a line crossing the boundary needs decoding.
        if !chunk_candidate {
            let block = &buf[..aligned];
            let skip_lf = usize::from(after_cr && block.first() == Some(&b'\n'));
            let data = &block[skip_lf..];
            if skip_lf != 0 {
                line_start = offset + 1;
            }
            after_cr = false;
            if let Some(first) = memchr::memchr2(b'\r', b'\n', data) {
                if !line.is_empty() {
                    line.extend_from_slice(&data[..first]);
                    if !emit(number, line_start, &line, matches_raw(&line)) {
                        return Ok(());
                    }
                    line.clear();
                }
                let last = memchr::memrchr2(b'\r', b'\n', data).unwrap();
                let breaks = memchr::memchr_iter(b'\n', data).count()
                    + memchr::memchr_iter(b'\r', data)
                        .filter(|&i| data.get(i + 1) != Some(&b'\n'))
                        .count();
                number += breaks;
                line_start = offset + (skip_lf + last + 1) as u64;
                line.extend_from_slice(&data[last + 1..]);
                after_cr = data.last() == Some(&b'\r');
                // A trailing CR may still acquire an LF in the next block. Its successor's
                // byte offset is not known yet, so defer the checkpoint in that case.
                if !after_cr && number - indexed_through >= INDEX_STEP {
                    source.remember(number, line_start);
                    indexed_through = number;
                }
            } else {
                line.extend_from_slice(data);
            }
            offset += aligned as u64;
            continue;
        }
        let mut i = 0;
        let mut seg = 0;
        while i < aligned {
            if after_cr {
                after_cr = false;
                if (width == 1 && buf[i] == 10)
                    || (width > 1 && enc.marker(&buf[i..i + width]) == 10)
                {
                    i += width;
                    seg = i;
                    line_start = offset + i as u64;
                    continue;
                }
            }
            let next = if width == 1 {
                memchr::memchr2(b'\r', b'\n', &buf[i..aligned])
            } else {
                buf[i..aligned]
                    .chunks_exact(width)
                    .position(|unit| matches!(enc.marker(unit), 10 | 13))
                    .map(|n| n * width)
            };
            let Some(relative) = next else { break };
            i += relative;
            let bytes = &buf[seg..i];
            let keep = if line.is_empty() {
                emit(number, line_start, bytes, chunk_candidate)
            } else {
                line.extend_from_slice(bytes);
                emit(number, line_start, &line, matches_raw(&line))
            };
            if !keep {
                return Ok(());
            }
            line.clear();
            number += 1;
            after_cr = if width == 1 {
                buf[i] == 13
            } else {
                enc.marker(&buf[i..i + width]) == 13
            };
            i += width;
            seg = i;
            line_start = offset + i as u64;
        }
        line.extend_from_slice(&buf[seg..aligned]);
        offset += aligned as u64;
        carry = total - aligned;
        buf.copy_within(aligned..total, 0);
    }
}
fn sample(r: &mut dyn Read) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(8192);
    r.take(8192).read_to_end(&mut head)?;
    Ok(head)
}
pub fn probe_encoding(node: &SourceNode) -> io::Result<String> {
    let mut label = String::new();
    let k = read_version(node, &AtomicBool::new(false))?;
    each_leaf_reader(&k, &AtomicBool::new(false), &mut |r| {
        let (enc, bom) = codec(&sample(r)?, None)?;
        label = match enc {
            Codec::Standard(e) if e == UTF_8 && bom != 0 => "UTF-8 BOM",
            Codec::Standard(e) => e.name(),
            Codec::Utf32(true) => "UTF-32LE",
            Codec::Utf32(false) => "UTF-32BE",
            Codec::Latin => "Latin-1",
            Codec::Binary => "二进制",
        }
        .into();
        Ok(())
    })?;
    Ok(label)
}
pub fn visit_lines(
    node: &SourceNode,
    encoding: Option<&str>,
    start_line: usize,
    cancel: &AtomicBool,
    visit: impl FnMut(usize, &str) -> bool,
) -> io::Result<()> {
    visit_candidates(node, encoding, start_line, cancel, |_| true, visit)
}
/// Skip complete UTF-8 chunks that cannot contain any match. A line spanning chunks is always
/// checked in full. Other codecs are decoded normally. `may_match` must be conservative.
pub fn visit_candidates(
    node: &SourceNode,
    encoding: Option<&str>,
    start_line: usize,
    cancel: &AtomicBool,
    may_match: impl Fn(&[u8]) -> bool,
    mut visit: impl FnMut(usize, &str) -> bool,
) -> io::Result<()> {
    check(cancel)?;
    if node.children.is_some() {
        return Err(bad("请选择日志文件"));
    }
    let k = read_version(node, cancel)?;
    let start = start_line.max(1);
    let label = encoding.unwrap_or("");
    if ["xls", "doc", "ppt", "pdf", "exe", "dll", "so", "class"].contains(
        &node
            .label
            .rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
    ) {
        return Ok(());
    }
    let source = Scan {
        key: &k,
        encoding: label,
        start,
        cancel,
    };
    let result = if let Some((mut file, base, size)) = leaf_range(&k)? {
        file.seek(SeekFrom::Start(base))?;
        let head = sample(&mut (&mut file).take(size))?;
        let (enc, bom) = codec(&head, encoding)?;
        let pos = if start > INDEX_STEP {
            let c = cache();
            c.indexes.get(&(k.clone(), label.into())).and_then(|v| {
                v.partition_point(|x| x.0 <= start)
                    .checked_sub(1)
                    .map(|i| v[i])
            })
        } else {
            None
        };
        let (number, off) = pos.unwrap_or((1, bom as u64));
        file.seek(SeekFrom::Start(
            base.checked_add(off).ok_or_else(|| bad("归档偏移溢出"))?,
        ))?;
        scan(
            &mut file.take(size.saturating_sub(off)),
            &source,
            enc,
            (number, off),
            &may_match,
            &mut visit,
        )
    } else {
        each_leaf_reader(&k, cancel, &mut |r| {
            let head = sample(r)?;
            let (enc, bom) = codec(&head, encoding)?;
            let mut all = (&head[bom..]).chain(r);
            scan(
                &mut all,
                &source,
                enc,
                (1, bom as u64),
                &may_match,
                &mut visit,
            )
        })
    };
    check(cancel)?;
    result?;
    if disk_stamp(&node.root)? != (k.1, k.2) {
        return Err(bad("读取期间文件发生变化，请重新搜索"));
    }
    Ok(())
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowRow {
    pub line_no: usize,
    pub text: String,
    pub offset: usize,
    pub total_chars: usize,
}
#[derive(Debug, Serialize)]
pub struct ReadWindow {
    pub rows: Vec<WindowRow>,
    pub eof: bool,
}
pub fn read_window(
    node: &SourceNode,
    encoding: Option<&str>,
    start_line: usize,
    count: usize,
    focus_line: usize,
    focus_column: usize,
    cancel: &AtomicBool,
) -> io::Result<ReadWindow> {
    let mut rows = vec![];
    let mut eof = true;
    visit_lines(node, encoding, start_line, cancel, |line_no, s| {
        if rows.len() >= count {
            eof = false;
            return false;
        }
        let total_chars = s.chars().count();
        let offset = if line_no == focus_line {
            focus_column
                .saturating_sub(4096)
                .min(total_chars.saturating_sub(8192))
        } else {
            0
        };
        let text = if total_chars <= 8192 {
            s.into()
        } else {
            s.chars().skip(offset).take(8192).collect()
        };
        rows.push(WindowRow {
            line_no,
            text,
            offset,
            total_chars,
        });
        true
    })?;
    Ok(ReadWindow { rows, eof })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    fn node(p: &Path) -> SourceNode {
        build_tree(&[p.to_string_lossy().into_owned()], &AtomicBool::new(false))
            .unwrap()
            .remove(0)
    }
    fn lines(n: &SourceNode, enc: Option<&str>, start: usize) -> Vec<(usize, String)> {
        let mut out = vec![];
        visit_lines(n, enc, start, &AtomicBool::new(false), |i, s| {
            out.push((i, s.to_owned()));
            true
        })
        .unwrap();
        out
    }
    #[test]
    fn mixed_newlines_codecs_and_binary() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mixed.log");
        let text = "首行\r\n\n中间\r最後一行";
        let expected: Vec<_> = ["首行", "", "中间", "最後一行"]
            .iter()
            .enumerate()
            .map(|(i, s)| (i + 1, s.to_string()))
            .collect();
        let mut variants = vec![
            (None, text.as_bytes().to_vec()),
            (Some("gb18030"), GB18030.encode(text).0.to_vec()),
        ];
        for le in [true, false] {
            let mut b = if le { vec![255, 254] } else { vec![254, 255] };
            for u in text.encode_utf16() {
                b.extend(if le { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            variants.push((None, b));
            let mut b = if le {
                vec![255, 254, 0, 0]
            } else {
                vec![0, 0, 254, 255]
            };
            for u in text.chars().map(u32::from) {
                b.extend(if le { u.to_le_bytes() } else { u.to_be_bytes() });
            }
            variants.push((None, b));
        }
        for (enc, data) in variants {
            fs::write(&p, data).unwrap();
            assert_eq!(lines(&node(&p), enc, 1), expected);
        }
        fs::write(&p, BIG5.encode("繁體臺灣\r測試").0).unwrap();
        assert_eq!(lines(&node(&p), Some("big5"), 2), [(2, "測試".into())]);
        fs::write(&p, [3, 0, 2, 8, 5, 4, 3, 9, 1, 2, 8]).unwrap();
        assert!(lines(&node(&p), None, 1).is_empty());
    }
    #[test]
    fn long_line_window_index_and_split_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("large.log");
        let mut text = "z".repeat(65533);
        text.push_str("needle\r\n");
        for i in 2..1504 {
            text.push_str(&format!("第{i}行\r\n"));
        }
        text.push_str(&"🧪".repeat(12_000));
        text.push_str("焦点");
        fs::write(&p, &text).unwrap();
        let n = node(&p);
        let c = AtomicBool::new(false);
        let mut hits = vec![];
        visit_candidates(
            &n,
            None,
            1,
            &c,
            |b| b.windows(6).any(|b| b == b"needle"),
            |i, s| {
                if s.contains("needle") {
                    hits.push(i);
                }
                true
            },
        )
        .unwrap();
        assert_eq!(hits, [1]);
        let rows = read_window(&n, None, 1025, 2, 0, 0, &c).unwrap();
        assert!(!rows.eof);
        assert_eq!(rows.rows[0].text, "第1025行");
        let last = read_window(&n, None, 1504, 1, 1504, 12000, &c).unwrap();
        assert!(last.eof);
        assert_eq!(last.rows[0].total_chars, 12002);
        assert_eq!(last.rows[0].offset, 3810);
        assert!(last.rows[0].text.ends_with("焦点"));
    }
    #[test]
    fn sparse_prefilter_agrees_across_chunk_and_crlf_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sparse.log");
        let block = 65536;
        let mut bytes = vec![239, 187, 191];
        let mut expected = Vec::new();
        let mut number = 1;
        for (ch, ending) in [("甲", "\r\n"), ("乙", "\r"), ("丙", "\n")] {
            for _ in 0..2400 {
                bytes.extend(ch.as_bytes());
                bytes.extend(ending.as_bytes());
                number += 1;
            }
            let size = block - ((bytes.len() - 3) % block);
            bytes.extend(std::iter::repeat_n(b'x', size + block - 2));
            bytes.extend(b"needle");
            bytes.extend(ending.as_bytes());
            expected.push(number);
            number += 1;
        }
        // A CR is the final byte in the block. Its LF is the next block's first byte.
        let size = block - ((bytes.len() - 3) % block);
        bytes.extend(std::iter::repeat_n(b'y', size - 1));
        bytes.extend(b"\r\n\nneedle");
        expected.push(number + 2);
        fs::write(&p, &bytes).unwrap();
        let n = node(&p);
        let c = AtomicBool::new(false);
        let mut found = Vec::new();
        visit_candidates(
            &n,
            None,
            1,
            &c,
            |data| memchr::memmem::find(data, b"needle").is_some(),
            |idx, line| {
                if line.contains("needle") {
                    found.push(idx);
                }
                true
            },
        )
        .unwrap();
        assert_eq!(found, expected);
        let all = lines(&n, None, 1);
        for row in expected {
            let view = read_window(&n, None, row, 1, row, 0, &c).unwrap();
            assert_eq!(view.rows[0].line_no, row);
            assert_eq!(view.rows[0].total_chars, all[row - 1].1.chars().count());
            assert!(all[row - 1].1.ends_with("needle"));
        }
    }
    #[test]
    fn gzip_leaves_stream_while_the_outer_tar_remains_seekable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bundle.tgz");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(b"alpha\nneedle\r\n").unwrap();
        let data = gz.finish().unwrap();
        let standalone = dir.path().join("single.log.gz");
        fs::write(&standalone, &data).unwrap();
        let standalone = node(&standalone);
        let single = &standalone.children.as_ref().unwrap()[0];
        for _ in 0..2 {
            assert_eq!(lines(single, None, 1).len(), 2);
            assert!(cached(&version(single).unwrap()).is_none());
        }
        let outer_gzip = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut tar = tar::Builder::new(outer_gzip);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_mode(0o644);
        hdr.set_size(data.len() as u64);
        tar.append_data(&mut hdr, "inner.log.gz", Cursor::new(data))
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
        let outer = node(&path);
        let mut container_key = version(&outer).unwrap();
        container_key.3.push(Step::Gunzip);
        let container = cached(&container_key).unwrap();
        let gzip = &outer.children.as_ref().unwrap()[0];
        let leaf = &gzip.children.as_ref().unwrap()[0];
        assert_eq!(
            lines(leaf, None, 1),
            [(1, "alpha".into()), (2, "needle".into())]
        );
        assert!(cached(&version(leaf).unwrap()).is_none());
        // This compressed member is already an addressable range in the parent tar.
        assert!(cached(&version(gzip).unwrap()).is_none());
        assert_eq!(lines(leaf, None, 2), [(2, "needle".into())]);
        let view = read_window(leaf, None, 2, 1, 2, 0, &AtomicBool::new(false)).unwrap();
        assert_eq!(view.rows[0].text, "needle");
        assert!(cached(&version(leaf).unwrap()).is_none());
        assert!(Arc::ptr_eq(&container, &cached(&container_key).unwrap()));
    }
    #[test]
    fn python_zip_bzip2_and_lzma_members() {
        // Python zipfile.writestr, methods ZIP_BZIP2 (12) and ZIP_LZMA (14).
        // Keep the cross-implementation fixture inline; runtime and tests need no Python.
        let hex = concat!(
            "504b03042e0000000c008318225042562d923a0000000f00000005000000622e6c6f6742",
            "5a6839314159265359e1d29e5500000741710012060500040100210000602000310340d0",
            "21a0d001c89049bcdee9f177245385090e1d29e550504b03043f0002000e008318225042",
            "562d92230000000f000000050000006c2e6c6f67090405005d000080000074a98ece851a",
            "ddae3d384fdda71749c8a51d657fffe26f8000504b01022e032e0000000c008318225042",
            "562d923a0000000f000000050000000000000000000000800100000000622e6c6f67504b",
            "01023f033f0002000e008318225042562d92230000000f00000005000000000000000000",
            "000080015d0000006c2e6c6f67504b0506000000000200020066000000a30000000000",
        );
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.zip");
        fs::write(&path, bytes).unwrap();
        let archive = node(&path);
        let members = archive.children.unwrap();
        assert_eq!(members.len(), 2);
        for member in members {
            assert_eq!(
                lines(&member, None, 1),
                [(1, "首行".into()), (2, "needle".into())],
                "{}",
                member.label
            );
        }
    }
    #[test]
    fn old_nodes_follow_reordered_nested_members_after_rotation() {
        fn write(path: &Path, members: &[(&str, &str)], rotated: bool) {
            let mut tar = tar::Builder::new(Vec::new());
            for (name, text) in members {
                let mut header = tar::Header::new_gnu();
                header.set_mode(0o644);
                header.set_size(text.len() as u64);
                tar.append_data(&mut header, name, text.as_bytes()).unwrap();
            }
            let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
            if rotated {
                zip.start_file("decoy", zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"wrong").unwrap();
            }
            zip.start_file("nested.tar", zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(&tar.into_inner().unwrap()).unwrap();
            zip.finish().unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("rotating.zip");
        write(
            &p,
            &[("a/log", "old"), ("b/log", "second"), ("gone", "removed")],
            false,
        );
        let root = node(&p);
        let leaves = root.children.as_ref().unwrap()[0]
            .children
            .as_ref()
            .unwrap();
        assert_eq!(lines(&leaves[0], None, 1)[0].1, "old");
        write(
            &p,
            &[("b/log", "new second"), ("a/log", "replacement")],
            true,
        );
        assert_eq!(lines(&leaves[0], None, 1)[0].1, "replacement");
        assert_eq!(lines(&leaves[1], None, 1)[0].1, "new second");
        assert!(probe_encoding(&leaves[2]).is_err());
    }
    #[test]
    fn nested_zip_tgz_gz_and_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("外层.zip");
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all("先\r\n命中\r尾".as_bytes()).unwrap();
        let payload = gz.finish().unwrap();
        let mut tar = tar::Builder::new(vec![]);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_mode(0o644);
        hdr.set_size(payload.len() as u64);
        tar.append_data(&mut hdr, "资料/内部.log.gz", Cursor::new(payload))
            .unwrap();
        let tar = tar.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        let payload = gz.finish().unwrap();
        let mut zip = zip::ZipWriter::new(File::create(&p).unwrap());
        zip.start_file("../目录/归档.tgz", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&payload).unwrap();
        zip.finish().unwrap();
        let root = node(&p);
        let leaf = &root.children.as_ref().unwrap()[0]
            .children
            .as_ref()
            .unwrap()[0]
            .children
            .as_ref()
            .unwrap()[0];
        assert!(leaf.display_path().contains("资料/内部.log.gz"));
        assert_eq!(lines(leaf, None, 2), [(2, "命中".into()), (3, "尾".into())]);
        assert_eq!(probe_encoding(leaf).unwrap(), "UTF-8");
        assert!(!dir.path().join("目录").exists());
        let c = AtomicBool::new(true);
        assert_eq!(
            read_window(leaf, None, 1, 1, 1, 0, &c).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        fs::write(p, b"rotated").unwrap();
        assert!(read_window(leaf, None, 1, 1, 1, 0, &AtomicBool::new(false)).is_err());
    }
}
