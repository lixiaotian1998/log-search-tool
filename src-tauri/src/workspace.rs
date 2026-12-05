use crate::search::{CompiledQuery, FileOutcome, Match, SearchOptions};
use crate::sources::{self, SourceNode};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

#[derive(Default)]
struct Catalog {
    roots: Vec<SourceNode>,
    paths: HashMap<String, Vec<usize>>,
}

impl Catalog {
    fn index(&mut self) {
        fn walk(
            nodes: &[SourceNode],
            path: &mut Vec<usize>,
            index: &mut HashMap<String, Vec<usize>>,
        ) {
            for (i, node) in nodes.iter().enumerate() {
                path.push(i);
                index
                    .entry(node.key.clone())
                    .or_insert_with(|| path.clone());
                if let Some(children) = &node.children {
                    walk(children, path, index);
                }
                path.pop();
            }
        }
        self.paths.clear();
        walk(&self.roots, &mut Vec::new(), &mut self.paths);
    }

    fn get(&self, key: &str) -> Option<&SourceNode> {
        let path = self.paths.get(key)?;
        let (first, tail) = path.split_first()?;
        let mut node = self.roots.get(*first)?;
        for &index in tail {
            node = node.children.as_ref()?.get(index)?;
        }
        Some(node)
    }

    fn leaves(&self) -> Vec<SourceNode> {
        fn gather(nodes: &[SourceNode], seen: &mut HashSet<String>, leaves: &mut Vec<SourceNode>) {
            for node in nodes {
                if let Some(children) = &node.children {
                    gather(children, seen, leaves);
                } else if seen.insert(node.key.clone()) {
                    leaves.push(node.clone());
                }
            }
        }
        let mut leaves = Vec::new();
        gather(&self.roots, &mut HashSet::new(), &mut leaves);
        leaves
    }
}

// Short lines already live in Match. Keep one on-disk copy per longer matched line
// so filters see the original search snapshot even after log rotation.
#[derive(Default)]
struct LongLines {
    offsets: HashMap<usize, (u64, usize)>,
    error: Option<String>,
}

impl LongLines {
    fn record(&mut self, spool: &Mutex<Option<File>>, number: usize, text: &str) {
        if self.error.is_some() {
            return;
        }
        let write = (|| -> io::Result<()> {
            let mut spool = spool.lock().unwrap();
            if spool.is_none() {
                *spool = Some(tempfile::tempfile()?);
            }
            let file = spool.as_mut().unwrap();
            let offset = file.stream_position()?;
            file.write_all(text.as_bytes())?;
            self.offsets.insert(number, (offset, text.len()));
            Ok(())
        })();
        self.error = write.err().map(|e| e.to_string());
    }

    fn matches(
        &self,
        spool: &Mutex<Option<File>>,
        hit: &Match,
        re: &regex::bytes::Regex,
        buffer: &mut Vec<u8>,
    ) -> Result<bool, String> {
        if let Some(error) = &self.error {
            return Err(format!("读取命中行快照失败：{error}"));
        }
        let Some(&(offset, size)) = self.offsets.get(&hit.line_no) else {
            return Ok(re.is_match(hit.line.as_bytes()));
        };
        let mut spool = spool.lock().unwrap();
        let file = spool.as_mut().unwrap();
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        buffer.resize(size, 0);
        file.read_exact(buffer).map_err(|e| e.to_string())?;
        Ok(re.is_match(buffer))
    }
}

struct StoredFile {
    outcome: FileOutcome,
    lines: LongLines,
}

#[derive(Serialize)]
pub struct FilterGroup {
    pub key: String,
    pub indices: Vec<usize>,
}
#[derive(Default, Serialize)]
pub struct FilterResults {
    pub groups: Vec<FilterGroup>,
    pub cancelled: bool,
}

pub struct SearchRun {
    id: u64,
    leaves: Vec<SourceNode>,
    outputs: Mutex<Vec<Option<Arc<StoredFile>>>>,
    spool: Mutex<Option<File>>,
    cancel: AtomicBool,
    finished: AtomicBool,
}

#[derive(Default)]
struct Inner {
    catalog: Catalog,
    search: Option<Arc<SearchRun>>,
}

impl Inner {
    fn require_idle(&self) -> Result<(), String> {
        if self
            .search
            .as_ref()
            .is_some_and(|run| !run.finished.load(Ordering::Acquire))
        {
            return Err("请先停止正在进行的搜索".into());
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Workspace {
    inner: Mutex<Inner>,
}

impl Workspace {
    pub fn roots(&self) -> Vec<SourceNode> {
        self.inner.lock().unwrap().catalog.roots.clone()
    }

    pub fn add(&self, paths: &[String]) -> Result<Vec<SourceNode>, String> {
        self.inner.lock().unwrap().require_idle()?;
        let additions =
            sources::build_tree(paths, &AtomicBool::new(false)).map_err(|e| e.to_string())?;
        let mut inner = self.inner.lock().unwrap();
        inner.require_idle()?;
        if !additions.is_empty() {
            for source in additions {
                if let Some(old) = inner.catalog.roots.iter_mut().find(|n| n.key == source.key) {
                    // Log rotation may replace an archive at the very same path.
                    *old = source;
                } else {
                    inner.catalog.roots.push(source);
                }
            }
            inner.catalog.index();
            inner.search = None;
        }
        Ok(inner.catalog.roots.clone())
    }

    pub fn remove(&self, key: &str) -> Result<Vec<SourceNode>, String> {
        fn drop_node(nodes: &mut Vec<SourceNode>, key: &str) {
            nodes.retain(|node| node.key != key);
            for node in nodes {
                if let Some(children) = &mut node.children {
                    drop_node(children, key);
                }
            }
        }
        let mut inner = self.inner.lock().unwrap();
        inner.require_idle()?;
        drop_node(&mut inner.catalog.roots, key);
        inner.catalog.index();
        inner.search = None;
        Ok(inner.catalog.roots.clone())
    }

    pub fn node(&self, key: &str) -> Result<SourceNode, String> {
        self.inner
            .lock()
            .unwrap()
            .catalog
            .get(key)
            .cloned()
            .ok_or_else(|| "文件已移除，请重新添加".into())
    }

    pub fn begin(
        &self,
        id: u64,
        options: &SearchOptions,
    ) -> Result<(Arc<SearchRun>, CompiledQuery), String> {
        let query = CompiledQuery::new(options)?;
        let mut inner = self.inner.lock().unwrap();
        inner.require_idle()?;
        let leaves = inner.catalog.leaves();
        if leaves.is_empty() {
            return Err("请先添加日志文件或文件夹".into());
        }
        let run = Arc::new(SearchRun {
            id,
            outputs: Mutex::new(vec![None; leaves.len()]),
            spool: Mutex::default(),
            leaves,
            cancel: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });
        inner.search = Some(run.clone());
        Ok((run, query))
    }

    pub fn stop(&self, id: u64) {
        if let Some(run) = &self.inner.lock().unwrap().search {
            if id == run.id {
                run.cancel.store(true, Ordering::Release);
            }
        }
    }

    pub fn shutdown(&self) {
        if let Some(run) = &self.inner.lock().unwrap().search {
            run.cancel.store(true, Ordering::Release);
        }
    }

    pub fn find_in_file(
        &self,
        key: &str,
        needle: &str,
        encoding: &str,
        cancel: &AtomicBool,
    ) -> Result<FileOutcome, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(FileOutcome {
                cancelled: true,
                ..Default::default()
            });
        }
        let node = self.node(key)?;
        if node.children.is_some() {
            return Err("请选择日志文件".into());
        }
        let query = CompiledQuery::new(&SearchOptions {
            patterns: vec![needle.to_owned()],
            ..Default::default()
        })?;
        Ok(query.scan_with(
            cancel,
            |visit| {
                sources::visit_candidates(
                    &node,
                    Some(encoding),
                    1,
                    cancel,
                    |block| query.may_match_utf8(block),
                    visit,
                )
            },
            |_| {},
        ))
    }

    pub fn filter_results(
        &self,
        id: u64,
        needle: &str,
        cancel: &AtomicBool,
    ) -> Result<FilterResults, String> {
        let run = self
            .inner
            .lock()
            .unwrap()
            .search
            .clone()
            .filter(|r| r.id == id && r.finished.load(Ordering::Acquire))
            .ok_or("请在本轮搜索结束后筛选")?;
        let re = regex::bytes::RegexBuilder::new(&regex::escape(needle))
            .case_insensitive(true)
            .build()
            .map_err(|e| e.to_string())?;
        let mut groups = Vec::new();
        let outputs = run.outputs.lock().unwrap().clone();
        let mut buffer = Vec::new();
        for (node, file) in run.leaves.iter().zip(outputs) {
            let Some(file) = file else { continue };
            let path_matches = re.is_match(node.display_path().as_bytes());
            let mut indices = Vec::new();
            let mut first = 0;
            for line in file.outcome.hits.chunk_by(|a, b| a.line_no == b.line_no) {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                if path_matches || file.lines.matches(&run.spool, &line[0], &re, &mut buffer)? {
                    indices.extend(first..first + line.len());
                }
                first += line.len();
            }
            if cancel.load(Ordering::Acquire) {
                break;
            }
            if !indices.is_empty() {
                groups.push(FilterGroup {
                    key: node.key.clone(),
                    indices,
                });
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(FilterResults {
                groups: Vec::new(),
                cancelled: true,
            });
        }
        Ok(FilterResults {
            groups,
            cancelled: false,
        })
    }

    pub fn export(&self, id: u64, path: &Path) -> Result<(), String> {
        let run = self
            .inner
            .lock()
            .unwrap()
            .search
            .clone()
            .ok_or("没有可导出的搜索")?;
        if run.id != id || !run.finished.load(Ordering::Acquire) {
            return Err("请在本轮搜索结束后导出".into());
        }
        let parent = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        let delimiter = if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
        {
            b'\t'
        } else {
            b','
        };
        run.write_export(file.as_file_mut(), delimiter)
            .map_err(|e| e.to_string())?;
        file.persist(path).map_err(|e| e.error.to_string())?;
        Ok(())
    }
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SearchEvent<'a> {
    Hits {
        request_id: u64,
        key: &'a str,
        hits: &'a [Match],
    },
    File {
        request_id: u64,
        key: &'a str,
        count: usize,
        error: Option<&'a str>,
        truncated: bool,
        cancelled: bool,
        files_done: usize,
        total_files: usize,
    },
    Done {
        request_id: u64,
        cancelled: bool,
        elapsed_ms: u64,
    },
}

impl SearchRun {
    pub fn execute(
        &self,
        query: &CompiledQuery,
        encoding: &str,
        emit: impl Fn(SearchEvent<'_>) + Sync,
    ) {
        let now = Instant::now();
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let total_files = self.leaves.len();
        let request_id = self.id;
        std::thread::scope(|scope| {
            for _ in 0..total_files.min(4) {
                scope.spawn(|| {
                    while !self.cancel.load(Ordering::Acquire) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(node) = self.leaves.get(index) else {
                            break;
                        };
                        let key = node.key.as_str();
                        let mut lines = LongLines::default();
                        let outcome = query.scan_recording(
                            &self.cancel,
                            |visit| {
                                sources::visit_candidates(
                                    node,
                                    Some(encoding),
                                    1,
                                    &self.cancel,
                                    |block| query.may_match_utf8(block),
                                    visit,
                                )
                            },
                            |hits| {
                                emit(SearchEvent::Hits {
                                    request_id,
                                    key,
                                    hits,
                                })
                            },
                            |number, text| lines.record(&self.spool, number, text),
                        );
                        let result = Arc::new(StoredFile { outcome, lines });
                        self.outputs.lock().unwrap()[index] = Some(result.clone());
                        emit(SearchEvent::File {
                            request_id,
                            key,
                            count: result.outcome.hits.len(),
                            error: result.outcome.error.as_deref(),
                            truncated: result.outcome.truncated,
                            cancelled: result.outcome.cancelled,
                            files_done: done.fetch_add(1, Ordering::Relaxed) + 1,
                            total_files,
                        });
                    }
                });
            }
        });
        self.finished.store(true, Ordering::Release);
        emit(SearchEvent::Done {
            request_id,
            cancelled: self.cancel.load(Ordering::Acquire),
            elapsed_ms: now.elapsed().as_millis() as u64,
        });
    }

    fn write_export(&self, mut stream: impl Write, delimiter: u8) -> io::Result<()> {
        stream.write_all(b"\xef\xbb\xbf")?;
        let mut csv = csv::WriterBuilder::new()
            .delimiter(delimiter)
            .terminator(csv::Terminator::CRLF)
            .from_writer(stream);
        csv.write_record(["文件", "行号", "内容"])?;
        let outputs = self.outputs.lock().unwrap().clone();
        for (node, result) in self.leaves.iter().zip(outputs) {
            if let Some(result) = result {
                let path = node.display_path();
                for hit in &result.outcome.hits {
                    csv.write_record([path.as_str(), &hit.line_no.to_string(), hit.line.as_str()])?;
                }
            }
        }
        csv.flush()
    }
}
