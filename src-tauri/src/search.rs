use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use fancy_regex::Regex as Pattern;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{self, BufRead},
    sync::{
        atomic::{AtomicBool, Ordering},
        LazyLock,
    },
};

const LIMIT: usize = 20_000;
const BATCH: usize = 128;
const PREVIEW: usize = 200;
static LEVEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:TRACE|DEBUG|INFO|WARN(?:ING)?|ERROR|FATAL)\b").unwrap());
static LOG_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9]{4}[-/][0-9]{2}[-/][0-9]{2}[ T][0-9]{2}:[0-9]{2}:[0-9]{2}(?:[.,][0-9]{1,6})?(?:Z|[+-][0-9]{2}:?[0-9]{2})?").unwrap()
});
static BOUND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:([0-9]{4}[-/][0-9]{2}[-/][0-9]{2})[ T])?([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:[.,]([0-9]{1,6}))?)?(Z|[+-][0-9]{2}:?[0-9]{2})?$").unwrap()
});

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SearchOptions {
    pub patterns: Vec<String>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub match_mode: String,
    pub exclude_patterns: Vec<String>,
    pub levels: Vec<String>,
    pub start_time: String,
    pub end_time: String,
    pub encoding: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Match {
    pub line_no: usize,
    pub line: String,
    pub start: usize,
    pub end: usize,
    pub preview_start: usize,
}
#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOutcome {
    pub hits: Vec<Match>,
    pub error: Option<String>,
    pub truncated: bool,
    pub cancelled: bool,
}

#[derive(Clone, Copy)]
struct Stamp {
    date: Option<NaiveDate>,
    time: NaiveTime,
    offset: Option<i64>,
}
impl Stamp {
    fn parse(text: &str, end: bool) -> Option<Self> {
        let c = BOUND.captures(text)?;
        let num = |i: usize| c.get(i)?.as_str().parse::<u32>().ok();
        let date = match c.get(1) {
            Some(m) => {
                let s = m.as_str().replace('/', "-");
                if s.starts_with("0000") {
                    return None;
                }
                Some(NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok()?)
            }
            None => None,
        };
        let micros = match c.get(5) {
            Some(m) => m.as_str().parse::<u32>().ok()? * 10u32.pow(6 - m.len() as u32),
            None if end => 999999,
            _ => 0,
        };
        let time = NaiveTime::from_hms_micro_opt(
            num(2)?,
            num(3)?,
            num(4).unwrap_or(if end { 59 } else { 0 }),
            micros,
        )?;
        let offset = match c.get(6).map(|m| m.as_str()) {
            None => None,
            Some(_) if date.is_none() => return None,
            Some("Z") => Some(0),
            Some(s) => {
                let v = s[1..].replace(':', "");
                let h = v[..2].parse::<i64>().ok()?;
                let m = v[2..].parse::<i64>().ok()?;
                if h > 23 || m > 59 {
                    return None;
                }
                Some((h * 60 + m) * if s.starts_with('-') { -1 } else { 1 })
            }
        };
        Some(Self { date, time, offset })
    }
    fn datetime(self, aware: bool) -> NaiveDateTime {
        self.date.unwrap().and_time(self.time)
            - Duration::minutes(if aware { self.offset.unwrap_or(0) } else { 0 })
    }
}

// Tokens protect group names, backreferences, escapes and character classes while adapting
// Python IGNORECASE. Rust already folds ſ and K, but treats dotted/dotless i separately.
static REGEX_TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?sx)
    \(\?P<[^>]+> | \(\?P=[^)]+\) | \(\?\([^)]+\) | \(\?\x23[^)]*\)
    | \(\?[aimsux-]+[:)] | \\[pPxuN]\{[^}]*\} | \\x[0-9a-fA-F]{2} | \\u[0-9a-fA-F]{4} | \\U[0-9a-fA-F]{8} | \\.
    | \[\^?\]?(?:\\.|[^\]\\])*\] | .").unwrap()
});

const PY_WORD: &str = r"(?-i:[\p{L}\p{N}_])";
const PY_NONWORD: &str = r"(?-i:[^\p{L}\p{N}_])";
static PY_BOUNDARY: LazyLock<String> =
    LazyLock::new(|| format!(r"(?:(?<={PY_WORD})(?!{PY_WORD})|(?<!{PY_WORD})(?={PY_WORD}))"));
// The original Python 3.14 executable treats both ends of empty input as non-word.
static PY_NONBOUNDARY: LazyLock<String> =
    LazyLock::new(|| format!(r"(?:(?<={PY_WORD})(?={PY_WORD})|(?<!{PY_WORD})(?!{PY_WORD}))"));
static CLASS_TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\\.|.").unwrap());

fn folded_class(body: &str, negative: bool, insensitive: bool) -> String {
    let prefix = if negative { "[^" } else { "[" };
    if insensitive {
        if let Ok(class) = Regex::new(&format!("(?i)^[{body}]$")) {
            let group = ["i", "I", "İ", "ı"];
            if group.iter().any(|c| class.is_match(c)) && !group.iter().all(|c| class.is_match(c)) {
                return format!("{prefix}[{body}]iIİı]");
            }
        }
    }
    format!("{prefix}{body}]")
}

fn python_class(token: &str, insensitive: bool) -> Result<String, String> {
    let Some(inner) = token.strip_prefix('[').and_then(|t| t.strip_suffix(']')) else {
        return Ok(token.to_owned());
    };
    let (negative, body) = inner
        .strip_prefix('^')
        .map_or((false, inner), |body| (true, body));
    let atoms = CLASS_TOKENS
        .find_iter(body)
        .map(|m| m.as_str())
        .collect::<Vec<_>>();
    let word = atoms.contains(&r"\w");
    let nonword = atoms.contains(&r"\W");
    let mut others = String::new();
    for (i, &a) in atoms.iter().enumerate() {
        match a {
            r"\w" | r"\W" => {}
            r"\b" => others.push_str(r"\x08"),
            r"\B" => return Err(r"正则表达式非法: 字符组中不能使用 \B".into()),
            "-" if i == 0 || i + 1 == atoms.len() => others.push_str(r"\x2d"),
            "-" if matches!(atoms[i - 1], r"\w" | r"\W")
                || matches!(atoms[i + 1], r"\w" | r"\W") =>
            {
                return Err(r"正则表达式非法: \w 或 \W 不能作为字符范围的端点".into())
            }
            _ => others.push_str(a),
        }
    }
    if !word && !nonword {
        return Ok(folded_class(&others, negative, insensitive));
    }
    if word && nonword {
        return Ok(if negative { "(?!)" } else { "(?s:.)" }.into());
    }
    let w = if word { PY_WORD } else { PY_NONWORD };
    let inverse = if word { PY_NONWORD } else { PY_WORD };
    if others.is_empty() {
        return Ok(if negative { inverse } else { w }.into());
    }
    let extra = folded_class(&others, false, insensitive);
    Ok(if negative {
        format!("(?:(?!{extra}){inverse})")
    } else {
        format!("(?:{w}|{extra})")
    })
}
fn ascii_shorthand(token: &str) -> Option<&'static str> {
    Some(match token {
        r"\w" => "[A-Za-z0-9_]",
        r"\W" => "[^A-Za-z0-9_]",
        r"\d" => "[0-9]",
        r"\D" => "[^0-9]",
        r"\s" => r"[\x09-\x0d\x20]",
        r"\S" => r"[^\x09-\x0d\x20]",
        _ => return None,
    })
}

fn ascii_class(token: &str, insensitive: bool) -> Result<String, String> {
    let body = &token[1..token.len() - 1];
    let (prefix, body) = body.strip_prefix('^').map_or(("", body), |b| ("^", b));
    let atoms: Vec<_> = CLASS_TOKENS.find_iter(body).map(|m| m.as_str()).collect();
    let mut positive = String::new();
    for (i, &atom) in atoms.iter().enumerate() {
        let inner = match atom {
            "-" if i == 0 || i + 1 == atoms.len() => r"\x2d",
            "-" if ascii_shorthand(atoms[i - 1]).is_some()
                || ascii_shorthand(atoms[i + 1]).is_some() =>
            {
                return Err("正则表达式非法: 字符类别不能作为范围端点".into())
            }
            r"\B" => return Err(r"正则表达式非法: 字符组中不能使用 \B".into()),
            r"\b" => r"\x08",
            "[" => r"\x5b",
            "]" => r"\x5d",
            "&" => r"\x26",
            "~" => r"\x7e",
            _ => ascii_shorthand(atom).unwrap_or(atom),
        };
        positive.push_str(inner);
    }
    let mut extra = String::new();
    if insensitive {
        let set = Regex::new(&format!("^[{positive}]$")).map_err(|e| e.to_string())?;
        for c in 'a'..='z' {
            let up = c.to_ascii_uppercase();
            match (set.is_match(&c.to_string()), set.is_match(&up.to_string())) {
                (true, false) => extra.push(up),
                (false, true) => extra.push(c),
                _ => {}
            }
        }
    }
    Ok(format!("(?-i:[{prefix}[{positive}]{extra}])"))
}

fn python_regex_pattern(source: &str, insensitive: bool) -> Result<String, String> {
    let mut flags = (insensitive, false, false); // i, x, ASCII
    let mut stack = Vec::new();
    let mut output = String::with_capacity(source.len());
    let mut cursor = 0;
    while let Some(m) = REGEX_TOKENS.find_at(source, cursor) {
        cursor = m.end();
        let token = m.as_str();
        if flags.1 && token == "#" {
            // Consume by byte offset; a comment may contain otherwise meaningful groups.
            let end = source[m.end()..]
                .find('\n')
                .map_or(source.len(), |n| m.end() + n + 1);
            if end < source.len() || source.ends_with('\n') {
                output.push('\n');
            }
            cursor = end;
            continue;
        }
        if token.starts_with("(?")
            && token.len() > 3
            && (token.ends_with(':') || token.ends_with(')'))
            && token[2..token.len() - 1]
                .bytes()
                .all(|b| b"aimsux-".contains(&b))
        {
            let spec = &token[2..token.len() - 1];
            if spec.contains('a') && spec.contains('u')
                || spec
                    .split_once('-')
                    .is_some_and(|(_, off)| off.contains(['a', 'u']))
            {
                return Err(format!("正则表达式非法: {token}"));
            }
            if token.ends_with(':') {
                stack.push(flags);
            }
            let mut enable = true;
            for flag in spec.bytes() {
                match flag {
                    b'-' => enable = false,
                    b'i' => flags.0 = enable,
                    b'x' => flags.1 = enable,
                    b'a' => flags.2 = true,
                    b'u' => flags.2 = false,
                    _ => {}
                }
            }
            let rest = spec.replace(['a', 'u'], "");
            if !rest.is_empty() || token.ends_with(':') {
                output.push_str("(?");
                output.push_str(&rest);
                output.push(token.chars().last().unwrap());
            }
            continue;
        } else if token == "(" || token.starts_with("(?P<") || token.starts_with("(?(") {
            stack.push(flags);
        } else if token == ")" {
            if let Some(saved) = stack.pop() {
                flags = saved;
            }
        } else if token.starts_with('[') {
            output.push_str(&if flags.2 {
                ascii_class(token, flags.0)?
            } else {
                python_class(token, flags.0)?
            });
            continue;
        } else if flags.2 {
            if let Some(set) = ascii_shorthand(token) {
                output.push_str(&format!("(?-i:{set})"));
                continue;
            }
            if matches!(token, r"\b" | r"\B") {
                let word = "(?-i:[A-Za-z0-9_])";
                let boundary = if token == r"\b" {
                    format!("(?:(?<={word})(?!{word})|(?<!{word})(?={word}))")
                } else {
                    format!("(?:(?<={word})(?={word})|(?<!{word})(?!{word}))")
                };
                output.push_str(&boundary);
                continue;
            }
            if flags.0 {
                if token.starts_with("(?P=")
                    || token.strip_prefix('\\').is_some_and(|s| {
                        s.as_bytes()
                            .first()
                            .is_some_and(|b| (b'1'..=b'9').contains(b))
                    })
                {
                    return Err("ASCII 忽略大小写作用域暂不支持反向引用".into());
                }
                let scalar = if token.starts_with(r"\x")
                    || token.starts_with(r"\u")
                    || token.starts_with(r"\U")
                {
                    u32::from_str_radix(&token[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                } else if token.chars().count() == 1 {
                    token.chars().next()
                } else {
                    None
                };
                if let Some(c) = scalar.filter(|c| c.is_alphabetic()) {
                    if c.is_ascii() {
                        output.push_str(&format!(
                            "(?-i:[{}{}])",
                            c.to_ascii_lowercase(),
                            c.to_ascii_uppercase()
                        ));
                    } else {
                        output.push_str(&format!("(?-i:{c})"));
                    }
                    continue;
                }
            }
        } else if let Some(word_token) = match token {
            r"\w" => Some(PY_WORD),
            r"\W" => Some(PY_NONWORD),
            r"\b" => Some(PY_BOUNDARY.as_str()),
            r"\B" => Some(PY_NONBOUNDARY.as_str()),
            _ => None,
        } {
            output.push_str(word_token);
            continue;
        } else if flags.0
            && (matches!(token, "i" | "I" | "İ" | "ı")
                || (token.starts_with("\\x")
                    || token.starts_with("\\u")
                    || token.starts_with("\\U"))
                    && u32::from_str_radix(&token[2..], 16)
                        .ok()
                        .is_some_and(|n| matches!(n, 73 | 105 | 304 | 305)))
        {
            output.push_str("[iIİı]");
            continue;
        }
        output.push_str(token);
    }
    Ok(output)
}

struct SearchPattern {
    regex: Pattern,
    nonempty: std::sync::OnceLock<Result<Pattern, String>>,
}
impl SearchPattern {
    // Python re.finditer retries at the same position after an empty match.
    // Anchor both ends to the attempted start to require positive consumption
    // without introducing a capture group (which would renumber backreferences).
    fn nonempty_at<'a>(
        &self,
        text: &'a str,
        start: usize,
    ) -> Result<Option<fancy_regex::Match<'a>>, String> {
        let checked = self.nonempty.get_or_init(|| {
            Pattern::new(&format!(r"(?:\G(?:{})(?!\G)|\G)", self.regex.as_str()))
                .map_err(|err| err.to_string())
        });
        checked
            .as_ref()
            .map_err(Clone::clone)?
            .find_from_pos(text, start)
            .map(|m| m.filter(|m| m.end() > m.start()))
            .map_err(|e| e.to_string())
    }
}
pub struct CompiledQuery {
    utf8_literals: Option<AhoCorasick>,
    include: Vec<SearchPattern>,
    exclude: Vec<SearchPattern>,
    all: bool,
    levels: HashSet<String>,
    start: Option<Stamp>,
    end: Option<Stamp>,
}
impl SearchOptions {
    pub fn compile(&self) -> Result<CompiledQuery, String> {
        let compile_patterns = |items: &[String]| {
            items
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let body = if self.regex {
                        python_regex_pattern(s, !self.case_sensitive)?
                    } else if self.case_sensitive {
                        regex::escape(s)
                    } else {
                        s.chars()
                            .map(|ch| match ch {
                                'i' | 'I' | 'İ' | 'ı' => "[iIİı]".to_owned(),
                                _ => regex::escape(&ch.to_string()),
                            })
                            .collect()
                    };
                    let expr = if self.case_sensitive {
                        body
                    } else {
                        format!("(?i){body}")
                    };
                    Pattern::new(&expr)
                        .map(|regex| SearchPattern {
                            regex,
                            nonempty: Default::default(),
                        })
                        .map_err(|e| format!("正则表达式非法: {e}"))
                })
                .collect::<Result<Vec<_>, String>>()
        };
        let bound = |v: Option<&str>, end| {
            v.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Stamp::parse(s, end).ok_or_else(|| format!("时间格式无效: {s}")))
                .transpose()
        };
        let start = bound(Some(&self.start_time), false)?;
        let end = bound(Some(&self.end_time), true)?;
        if let (Some(a), Some(b)) = (start, end) {
            if a.date.is_some() != b.date.is_some() {
                return Err("开始和结束时间必须同时使用日期时间或时刻".into());
            }
            if a.offset.is_some() != b.offset.is_some() {
                return Err("开始和结束时间的时区格式必须一致".into());
            }
            if a.date.is_some() && a.datetime(true) > b.datetime(true) {
                return Err("开始时间不能晚于结束时间".into());
            }
        }
        if !matches!(self.match_mode.as_str(), "" | "any" | "all") {
            return Err("未知关键词匹配方式".into());
        }
        // Byte filtering must be a superset of the Unicode matcher. In particular
        // Python IGNORECASE also matches İ, ı, ſ and K for ASCII i, s and k.
        let literals: Vec<_> = self.patterns.iter().filter(|s| !s.is_empty()).collect();
        let byte_safe = !self.regex
            && !literals.is_empty()
            && literals.iter().all(|p| {
                !p.contains(['\u{fffd}', '\r', '\n'])
                    && (self.case_sensitive
                        || p.chars().all(|ch| {
                            if ch.is_ascii() {
                                !matches!(ch.to_ascii_lowercase(), 'i' | 's' | 'k')
                            } else {
                                ch.to_lowercase().eq(ch.to_uppercase())
                            }
                        }))
            });
        let utf8_literals = if byte_safe {
            AhoCorasickBuilder::new()
                .ascii_case_insensitive(!self.case_sensitive)
                .build(literals)
                .ok()
        } else {
            None
        };
        Ok(CompiledQuery {
            utf8_literals,
            include: compile_patterns(&self.patterns)?,
            exclude: compile_patterns(&self.exclude_patterns)?,
            all: self.match_mode == "all",
            levels: self
                .levels
                .iter()
                .map(|s| s.to_uppercase())
                .map(|s| if s == "WARNING" { "WARN".into() } else { s })
                .collect(),
            start,
            end,
        })
    }
}
impl CompiledQuery {
    pub fn may_match_utf8(&self, block: &[u8]) -> bool {
        self.utf8_literals
            .as_ref()
            .is_none_or(|finder| finder.is_match(block))
    }
    fn accepts_time(&self, v: Stamp) -> Result<bool, String> {
        let bound = self.start.or(self.end).unwrap();
        if bound.date.is_none() {
            let after = self.start.is_none_or(|s| v.time >= s.time);
            let before = self.end.is_none_or(|e| v.time <= e.time);
            let overnight = self
                .start
                .zip(self.end)
                .is_some_and(|(s, e)| s.time > e.time);
            return Ok(if overnight {
                after || before
            } else {
                after && before
            });
        }
        let aware = bound.offset.is_some();
        if aware && v.offset.is_none() {
            return Err("日志时间无时区，无法与带时区筛选时间比较".into());
        }
        let t = v.datetime(aware);
        Ok(self.start.is_none_or(|s| t >= s.datetime(aware))
            && self.end.is_none_or(|e| t <= e.datetime(aware)))
    }

    pub fn new(options: &SearchOptions) -> Result<Self, String> {
        options.compile()
    }

    /// Batches borrow the current file's hits and are provisional until completion.
    pub fn scan<R: BufRead>(
        &self,
        reader: R,
        cancel: &AtomicBool,
        on_batch: impl FnMut(&[Match]),
    ) -> FileOutcome {
        self.scan_with(
            cancel,
            |visit| Self::read_lines(reader, cancel, visit),
            on_batch,
        )
    }

    /// The source owns decoding, newline normalization and archive caches.
    /// A late read or matching error retracts any provisional batches for this file.
    pub fn scan_with(
        &self,
        cancel: &AtomicBool,
        read: impl FnOnce(&mut dyn FnMut(usize, &str) -> bool) -> io::Result<()>,
        on_batch: impl FnMut(&[Match]),
    ) -> FileOutcome {
        self.scan_recording(cancel, read, on_batch, |_, _| {})
    }

    pub(crate) fn scan_recording(
        &self,
        cancel: &AtomicBool,
        read: impl FnOnce(&mut dyn FnMut(usize, &str) -> bool) -> io::Result<()>,
        mut on_batch: impl FnMut(&[Match]),
        mut on_long_line: impl FnMut(usize, &str),
    ) -> FileOutcome {
        let mut result = FileOutcome::default();
        if self.include.is_empty()
            && self.exclude.is_empty()
            && self.levels.is_empty()
            && self.start.is_none()
            && self.end.is_none()
        {
            return result;
        }
        let mut sent = 0;
        let mut matched_error = None;
        let mut last_sent = std::time::Instant::now();
        let read_result = read(&mut |line_no, text| {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let first = result.hits.len();
            let remaining = LIMIT - first;
            match self.visit_line(text, line_no, remaining, cancel, |hit| {
                result.hits.push(hit);
                if sent == 0
                    || result.hits.len() - sent >= BATCH
                    || last_sent.elapsed().as_millis() >= 80
                {
                    on_batch(&result.hits[sent..]);
                    sent = result.hits.len();
                    last_sent = std::time::Instant::now();
                }
            }) {
                Ok(truncated) => {
                    if result
                        .hits
                        .get(first)
                        .is_some_and(|hit| hit.line.len() != text.len())
                    {
                        on_long_line(line_no, text);
                    }
                    result.truncated = truncated;
                    !truncated
                }
                Err(err) => {
                    matched_error = Some(err);
                    false
                }
            }
        });
        result.cancelled = cancel.load(Ordering::Relaxed);
        result.error = matched_error.or_else(|| {
            read_result.err().and_then(|err| {
                if result.cancelled && err.kind() == io::ErrorKind::Interrupted {
                    None
                } else {
                    Some(err.to_string())
                }
            })
        });
        if result.error.is_some() {
            result.hits.clear();
        } else if sent < result.hits.len() {
            on_batch(&result.hits[sent..]);
        }
        result
    }
    fn read_lines<R: BufRead>(
        mut reader: R,
        cancel: &AtomicBool,
        visit: &mut dyn FnMut(usize, &str) -> bool,
    ) -> io::Result<()> {
        let mut line = Vec::new();
        let mut line_no = 0;
        let mut skip_lf = false;
        loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let buf = reader.fill_buf()?;
            if skip_lf && buf.first() == Some(&b'\n') {
                reader.consume(1);
                skip_lf = false;
                continue;
            }
            let eof = buf.is_empty();
            if eof && line.is_empty() {
                break;
            }
            let count = buf
                .iter()
                .position(|b| matches!(b, b'\n' | b'\r'))
                .unwrap_or(buf.len());
            line.extend_from_slice(&buf[..count]);
            let delimiter = buf.get(count).copied();
            reader.consume(count + usize::from(delimiter.is_some()));
            skip_lf = delimiter == Some(b'\r');
            if delimiter.is_none() && !eof {
                continue;
            }
            line_no += 1;
            let text = std::str::from_utf8(&line)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if !visit(line_no, text) {
                break;
            }
            line.clear();
        }
        Ok(())
    }
    fn visit_line(
        &self,
        line: &str,
        line_no: usize,
        remaining: usize,
        cancel: &AtomicBool,
        mut record: impl FnMut(Match),
    ) -> Result<bool, String> {
        for re in &self.exclude {
            if re.regex.is_match(line).map_err(|e| e.to_string())? {
                return Ok(false);
            }
        }
        let level = if !self.levels.is_empty() || self.include.is_empty() {
            LEVEL.find(line)
        } else {
            None
        };
        if !self.levels.is_empty() {
            let Some(m) = level else { return Ok(false) };
            let l = m.as_str().to_uppercase();
            if !self
                .levels
                .contains(if l == "WARNING" { "WARN" } else { &l })
            {
                return Ok(false);
            }
        }
        let stamp = if self.start.is_some() || self.end.is_some() {
            let Some(m) = LOG_TIME.find(line) else {
                return Ok(false);
            };
            let Some(t) = Stamp::parse(m.as_str(), false) else {
                return Ok(false);
            };
            if !self.accepts_time(t)? {
                return Ok(false);
            }
            Some(m)
        } else {
            None
        };
        if self.all && self.include.len() > 1 {
            for re in &self.include {
                if !re.regex.is_match(line).map_err(|e| e.to_string())? {
                    return Ok(false);
                }
            }
        }
        // Build the UTF-8 -> character index only for matching non-ASCII lines, once per line.
        let mut offsets = None;
        let mut ascii = None;
        let mut make_hit = |start: usize, end: usize| {
            let (s, e, total, bytes) = if *ascii.get_or_insert_with(|| line.is_ascii()) {
                (start, end, line.len(), None)
            } else {
                let index = offsets.get_or_insert_with(|| {
                    line.char_indices()
                        .map(|(i, _)| i)
                        .chain(std::iter::once(line.len()))
                        .collect::<Vec<_>>()
                });
                (
                    index.binary_search(&start).unwrap(),
                    index.binary_search(&end).unwrap(),
                    index.len() - 1,
                    Some(index),
                )
            };
            let preview_start = if total <= PREVIEW {
                0
            } else {
                s.saturating_sub(30)
            };
            let stop = (preview_start + PREVIEW).min(total);
            let fragment = if let Some(idx) = bytes {
                &line[idx[preview_start]..idx[stop]]
            } else {
                &line[preview_start..stop]
            };
            Match {
                line_no,
                line: fragment.to_owned(),
                start: s,
                end: e,
                preview_start,
            }
        };
        if self.include.is_empty() {
            if remaining == 0 {
                return Ok(true);
            }
            let hit = if let Some(m) = stamp.or(level) {
                make_hit(m.start(), m.end())
            } else {
                let end = line
                    .char_indices()
                    .nth(PREVIEW)
                    .map_or(line.len(), |(i, _)| i);
                make_hit(0, end)
            };
            record(hit);
            return Ok(false);
        }
        let mut seen = HashSet::new();
        let mut count = 0;
        for re in &self.include {
            let mut pos = 0;
            while pos <= line.len() {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let Some(mut m) = re
                    .regex
                    .find_from_pos(line, pos)
                    .map_err(|e| e.to_string())?
                else {
                    break;
                };
                if m.start() == m.end() {
                    if m.start() == line.len() {
                        break;
                    }
                    if let Some(nonempty) = re.nonempty_at(line, m.start())? {
                        m = nonempty
                    } else {
                        pos = m.start() + line[m.start()..].chars().next().unwrap().len_utf8();
                        continue;
                    }
                }
                pos = m.end();
                if self.include.len() > 1 && !seen.insert((m.start(), m.end())) {
                    continue;
                }
                if count == remaining {
                    return Ok(true);
                }
                record(make_hit(m.start(), m.end()));
                count += 1;
            }
        }
        Ok(false)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};
    fn run(q: SearchOptions, text: &str) -> FileOutcome {
        CompiledQuery::new(&q).unwrap().scan(
            BufReader::with_capacity(3, Cursor::new(text)),
            &AtomicBool::new(false),
            |_| {},
        )
    }
    #[test]
    fn unicode_literals_newlines_and_preview() {
        let opts = SearchOptions {
            patterns: vec!["id".into()],
            ..Default::default()
        };
        let text = format!("miss\r\nİd\rıD\n{}ID", "🙂".repeat(245));
        let found = run(opts, &text);
        assert!(found.error.is_none());
        assert_eq!(
            found
                .hits
                .iter()
                .map(|h| (h.line_no, h.start, h.end, h.preview_start))
                .collect::<Vec<_>>(),
            [(2, 0, 2, 0), (3, 0, 2, 0), (4, 245, 247, 215)]
        );
    }
    #[test]
    fn all_regex_backreferences_deduplicate_and_exclude() {
        let q = SearchOptions {
            patterns: vec![r"(?P<x>foo)(?P=x)".into(), r"foofoo(?=!)".into()],
            regex: true,
            match_mode: "all".into(),
            exclude_patterns: vec!["skip".into()],
            ..Default::default()
        };
        let result = run(q, "foofoo\nfoofoo!\nfoofoo! skip");
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].line_no, 2);
    }
    #[test]
    fn wall_clock_uses_displayed_time_and_end_includes_full_minute() {
        let q = SearchOptions {
            levels: vec!["WARN".into()],
            start_time: "23:00".into(),
            end_time: "01:00".into(),
            ..Default::default()
        };
        let r=run(q,"2024-01-01T01:00:59.999999+0800 WARNING\n2024/01/01 12:00:00 WARN\n2024-01-01T23:00:00Z WARN\n2024-01-01T23:00:00Z INFO");
        assert_eq!(r.hits.iter().map(|h| h.line_no).collect::<Vec<_>>(), [1, 3]);
    }
    #[test]
    fn timezone_error_retracts_preliminary_hits() {
        let q = SearchOptions {
            start_time: "2024-01-01T08:00+08:00".into(),
            ..Default::default()
        };
        let mut batches = vec![];
        let result = q.compile().unwrap().scan(
            Cursor::new("2024-01-01T00:00:00Z\n2024-01-01 01:00:00"),
            &AtomicBool::new(false),
            |b| batches.push(b.len()),
        );
        assert_eq!(batches, [1]);
        assert!(result.error.unwrap().contains("时区"));
        assert!(result.hits.is_empty());
    }
    #[test]
    fn filter_only_truncates_only_when_an_extra_matching_line_exists() {
        let query = SearchOptions {
            levels: vec!["WARN".into()],
            ..Default::default()
        }
        .compile()
        .unwrap();
        let mut input = "WARN\n".repeat(LIMIT);
        input.push_str("INFO\n");
        for over_limit in [false, true] {
            if over_limit {
                input.push_str("WARN\n");
            }
            let result = query.scan(input.as_bytes(), &AtomicBool::new(false), |_| {});
            assert_eq!(result.hits.len(), LIMIT);
            assert_eq!(result.truncated, over_limit);
        }
    }
    #[test]
    fn progressive_batches_limit_and_cancel() {
        let q = SearchOptions {
            patterns: vec!["x".into()],
            ..Default::default()
        }
        .compile()
        .unwrap();
        let text = "x\n".repeat(LIMIT + 2);
        let mut batches = vec![];
        let result = q.scan(text.as_bytes(), &AtomicBool::new(false), |b| {
            batches.push(b.len())
        });
        assert!(result.truncated);
        assert_eq!(result.hits.len(), LIMIT);
        assert_eq!(batches[0], 1);
        assert_eq!(batches[1], 128);
        assert_eq!(batches.iter().sum::<usize>(), LIMIT);
        let cancel = AtomicBool::new(false);
        let result = q.scan(text.as_bytes(), &cancel, |_| {
            cancel.store(true, Ordering::Relaxed)
        });
        assert!(result.cancelled);
        assert_eq!(result.hits.len(), 1);
    }
    #[test]
    fn python_regex_positions_and_empty_alternatives() {
        type Spans = [(usize, usize)];
        let cases: &[(&str, &str, &Spans)] = &[
            (r"(?a)\b\w+\b", "中fooK9", &[(1, 4), (5, 6)]),
            (r"(?a:[a-z]+)", "KİıſKs", &[(0, 1), (5, 6)]),
            (r"(?a:\w(?u:\w)\w)\w", "a中Ké", &[(0, 4)]),
            (r"(?a:\d\s)", "١ 1 2 ", &[(2, 4)]),
            (r"[a-z]+", "İıſK!", &[(0, 4)]),
            (r"[^a-z]+", "İıſK!", &[(4, 5)]),
            (r"[i-]+", "ı-İ!", &[(0, 3)]),
            (r"i(?-i:i)", "İi İİ", &[(0, 2)]),
            (r"(?P<id>foo)(?P=id)", "foofoo", &[(0, 6)]),
            (r"(?<=🙂)i(?=!)", "🙂İ!", &[(1, 2)]),
            (r".*?", "🙂中", &[(0, 1), (1, 2)]),
            (r"(?=a)|ab", "ababc", &[(0, 2), (2, 4)]),
            (r"\b", "ab cd", &[]),
        ];
        for (pattern, line, expected) in cases.iter().copied() {
            let opts = SearchOptions {
                regex: true,
                patterns: vec![pattern.to_owned()],
                ..Default::default()
            };
            let found = run(opts, line);
            assert!(found.error.is_none(), "{pattern}: {:?}", found.error);
            assert_eq!(
                found
                    .hits
                    .iter()
                    .map(|h| (h.start, h.end))
                    .collect::<Vec<_>>(),
                expected,
                "{pattern}"
            );
        }
    }

    #[test]
    fn unsupported_ascii_backreferences_and_invalid_ranges_are_reported_at_compile_time() {
        for p in [r"(?a)(foo)\1", r"(?a)(?P<w>foo)(?P=w)", "(?au:x)"] {
            assert!(SearchOptions {
                regex: true,
                patterns: vec![p.into()],
                ..Default::default()
            }
            .compile()
            .is_err());
        }
        for p in [r"[a-\w]", r"[\W-d]", r"[\B]"] {
            assert!(SearchOptions {
                regex: true,
                patterns: vec![p.into()],
                ..Default::default()
            }
            .compile()
            .is_err());
        }
        for p in [r"\(\?a\)", r"(?x)# (?a)"] {
            assert!(SearchOptions {
                regex: true,
                patterns: vec![p.into()],
                ..Default::default()
            }
            .compile()
            .is_ok());
        }
    }
    // Run explicitly on WSL with `cargo test python_oracle -- --ignored`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "uses the system Python 3 as an independent compatibility oracle"]
    fn python_oracle() {
        let script = r#"import re, sys
pattern, line = sys.argv[1:]
print(' '.join(f'{m.start()}-{m.end()}' for m in re.finditer(pattern, line, re.I) if m.end() != m.start()))"#;
        let data = "🙂中文 ıİſK kK sS éÉ ä ١  Id iD foofoo foo! 2024 ababa Äß αΣ -! e\u{301} a\u{345} x\u{203f}y\u{200d}²Ⅷ \u{8} \\w";
        for p in [
            r"(?a)\b\w+\b",
            r"(?a:\B.)",
            r"(?a:\s|\d)",
            r"(?a:[\D\s]+)",
            r"(?a:[^\W\d]+)",
            r"(?a:[a-zÉ-]+)",
            r"(?ai:[^H-J]+)",
            r"(?a:K|İ|ſ|K|中|Ä)",
            r"(?a:\x49|\u0130)",
            r"(?a:(?u:\w+)\W)\w",
            r"(?a:(?-i:k))|k",
            r"(?a:\w)(?u:\w)",
            r"[a-z]+",
            r"[^h-j]+",
            r"[I-]+",
            r"[\u0130]+",
            r"(?i:id)",
            r"(?-i:i)",
            r"i|k|s",
            r"(?<=🙂)中(?=文)",
            r"(foo)\1",
            r"(?P<id>foo)(?P=id)",
            r"\b\w+\b",
            r"\w{2}",
            r"\W",
            r"[\w.,-]+",
            r"[^\w.,-]+",
            r"[\W0-9]+",
            r"[^\W0-9]+",
            r"[\w\W]+",
            r"[^\w\W]",
            r"[\b]+",
            r"[\\w]+",
            r"\\b",
            r"\B.",
            r".\b",
            r"\b.",
            r"(?-i:[\wi])",
            r"(?<=\w)\W",
            r"(?=a)|aba",
            r".*?",
            r"\b",
            r"$",
            r"(?x)i # inline comment",
            r"(?x)(?=a)|a # trailing comment",
        ] {
            let out = std::process::Command::new("python3")
                .args(["-c", script, p, data])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{p}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let found = run(
                SearchOptions {
                    regex: true,
                    patterns: vec![p.into()],
                    ..Default::default()
                },
                data,
            );
            assert!(found.error.is_none(), "{p}: {:?}", found.error);
            let actual = found
                .hits
                .iter()
                .map(|h| format!("{}-{}", h.start, h.end))
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(actual, String::from_utf8(out.stdout).unwrap().trim(), "{p}");
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "uses the system Python 3 as an independent compatibility oracle"]
    fn python_oracle_time_and_decoded_columns() {
        let script = r#"from datetime import datetime as D
start=D.fromisoformat('2024-01-01T23:30:00+08:00'); end=D.fromisoformat('2024-01-02T00:00:59.999999+08:00')
for raw in ('2024-01-01T15:29:59Z','2024-01-01T15:30:00Z','2024-01-02T01:00:59.999999+09:00','2024-01-02T00:01:00+08:00'):
    print(int(start<=D.fromisoformat(raw)<=end),raw)
line=('汉'*260+'匹配'+'尾'*210).encode('gbk').decode('gbk'); s=line.index('匹配'); print(s,s+2,s-30,line[s-30:s-30+200],line)
"#;
        let out = std::process::Command::new("python3")
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(out.status.success());
        let txt = String::from_utf8(out.stdout).unwrap();
        let mut rows = txt.lines();
        let q = SearchOptions {
            start_time: "2024-01-01T23:30+0800".into(),
            end_time: "2024-01-02T00:00+08:00".into(),
            ..Default::default()
        }
        .compile()
        .unwrap();
        for row in rows.by_ref().take(4) {
            let (expected, line) = row.split_once(' ').unwrap();
            let result = q.scan(line.as_bytes(), &AtomicBool::new(false), |_| {});
            assert!(result.error.is_none());
            assert_eq!(
                result.hits.len(),
                expected.parse::<usize>().unwrap(),
                "{line}"
            );
        }
        let fields = rows.next().unwrap().split(' ').collect::<Vec<_>>();
        let q = SearchOptions {
            patterns: vec!["匹配".into()],
            ..Default::default()
        };
        let result = run(q, fields[4]);
        assert_eq!(result.hits.len(), 1);
        let h = &result.hits[0];
        assert_eq!(
            (h.start, h.end, h.preview_start),
            (
                fields[0].parse().unwrap(),
                fields[1].parse().unwrap(),
                fields[2].parse().unwrap()
            )
        );
        assert_eq!(h.line, fields[3]);
    }
}
