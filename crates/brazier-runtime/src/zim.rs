//! Reader for [ZIM] archives, the format Kiwix uses for offline Wikipedia.
//!
//! Current text-only Wikipedia dumps are ZIM 6.3. Their title order lives in an
//! uncompressed blob at `X/listing/titleOrdered/v1` rather than in the legacy
//! header table (whose offset is `u64::MAX` when the new listing is used).
//! Article HTML is stored in zstd clusters. This reader memory-maps the file
//! and binary-searches those indexes, so a multi-gigabyte archive is not loaded
//! into RAM to look up one title.
//!
//! [ZIM]: https://wiki.openzim.org/wiki/ZIM_file_format

use std::borrow::Cow;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, bail};
use memmap2::Mmap;

const MAGIC: u32 = 0x044D_495A;
const REDIRECT_MIME: u16 = 0xffff;
const LINK_TARGET_MIME: u16 = 0xfffe;
const DELETED_MIME: u16 = 0xfffd;
const MAX_DIRENT: usize = 64 * 1024;
const MAX_BLOB: usize = 4 * 1024 * 1024;
const MAX_CLUSTER: usize = 64 * 1024 * 1024;
const MAX_TITLE_INDEX: usize = 128 * 1024 * 1024;
const MAX_REDIRECTS: u32 = 8;

/// One directory entry. A redirect carries no cluster of its own.
#[derive(Debug, Clone)]
pub struct Article {
    pub namespace: char,
    pub path: String,
    pub title: String,
    pub mime: String,
    pub index: u32,
    redirect: Option<u32>,
    cluster: u32,
    blob: u32,
}

impl Article {
    pub fn is_redirect(&self) -> bool {
        self.redirect.is_some()
    }
}

struct Header {
    article_count: u32,
    cluster_count: u32,
    url_ptr_pos: u64,
    title_ptr_pos: u64,
    cluster_ptr_pos: u64,
    mime_list_pos: u64,
    checksum_pos: u64,
}

/// A memory-mapped ZIM archive.
pub struct Zim {
    mmap: Mmap,
    header: Header,
    mimes: Vec<String>,
}

impl Zim {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        // Safety: the file is opened read-only and nothing writes through this
        // map. A later install renames a new inode into place, which on Unix
        // leaves an existing map attached to the inode it opened.
        let mmap = unsafe { Mmap::map(&file) }.context("map ZIM archive")?;
        if mmap.len() < 80 {
            bail!("ZIM archive is too small to contain a header");
        }
        let header = read_header(&mmap)?;
        let mimes = read_mimes(&mmap, &header)?;
        Ok(Self {
            mmap,
            header,
            mimes,
        })
    }

    pub fn find_url(&self, namespace: char, path: &str) -> anyhow::Result<Option<Article>> {
        let count = self.header.article_count;
        if count == 0 || path.is_empty() {
            return Ok(None);
        }
        let index = self.lower_bound(count, |index| {
            let article = self.article_at(index)?;
            Ok(cmp_entry(article.namespace, &article.path, namespace, path).is_lt())
        })?;
        if index >= count {
            return Ok(None);
        }
        let article = self.article_at(index)?;
        if article.namespace == namespace && article.path == path {
            Ok(Some(article))
        } else {
            Ok(None)
        }
    }

    /// Titles in `namespace` that start with `prefix`, in archive order.
    pub fn title_prefix(
        &self,
        namespace: char,
        prefix: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<Article>> {
        if prefix.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let index = self.title_bytes()?;
        let count = index.len();
        if count == 0 {
            return Ok(Vec::new());
        }
        let start = self.lower_bound(count, |slot| {
            let article = self.article_at(index.article_index(slot)?)?;
            Ok(cmp_entry(article.namespace, &article.title, namespace, prefix).is_lt())
        })?;
        let mut found = Vec::new();
        for slot in start..count {
            if found.len() == limit {
                break;
            }
            let article = self.article_at(index.article_index(slot)?)?;
            if article.namespace != namespace || !article.title.starts_with(prefix) {
                break;
            }
            found.push(article);
        }
        Ok(found)
    }

    /// Number of directory entries, in every namespace.
    pub fn entry_count(&self) -> u32 {
        self.header.article_count
    }

    /// Directory entry `index`, in URL order.
    pub fn entry_at(&self, index: u32) -> anyhow::Result<Article> {
        self.article_at(index)
    }

    /// A value from the archive's `M` namespace, such as `Date` or `License`.
    pub fn metadata(&self, key: &str) -> Option<String> {
        let article = self.find_url('M', key).ok()??;
        let (_, bytes) = self.read(&article).ok()?;
        let text = String::from_utf8_lossy(&bytes).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Follow redirects and return the target entry plus its raw bytes.
    pub fn read(&self, article: &Article) -> anyhow::Result<(Article, Vec<u8>)> {
        let resolved = self.resolve(article)?;
        if resolved.redirect.is_some() {
            bail!("Wikipedia redirect did not resolve to an article");
        }
        let bytes = self.read_blob(resolved.cluster, resolved.blob)?;
        Ok((resolved, bytes))
    }

    fn resolve(&self, article: &Article) -> anyhow::Result<Article> {
        let mut current = article.clone();
        for _ in 0..MAX_REDIRECTS {
            let Some(target) = current.redirect else {
                return Ok(current);
            };
            if target >= self.header.article_count {
                bail!("Wikipedia redirect points outside the archive");
            }
            current = self.article_at(target)?;
        }
        bail!("Wikipedia redirect chain is too long");
    }

    fn title_bytes(&self) -> anyhow::Result<TitleIndex<'_>> {
        if let Some(article) = self.find_url('X', "listing/titleOrdered/v1")? {
            if article.redirect.is_some() {
                bail!("Wikipedia title index is a redirect");
            }
            if let Some(range) = self.uncompressed_blob_range(article.cluster, article.blob)? {
                if range.end - range.start > MAX_TITLE_INDEX {
                    bail!("Wikipedia title index is larger than {MAX_TITLE_INDEX} bytes");
                }
                return Ok(TitleIndex {
                    bytes: Cow::Borrowed(&self.mmap[range.start..range.end]),
                });
            }
            let owned = self.read_blob(article.cluster, article.blob)?;
            return Ok(TitleIndex {
                bytes: Cow::Owned(owned),
            });
        }
        if self.header.title_ptr_pos != u64::MAX {
            let bytes = self.header.article_count as usize * 4;
            let start = self.header.title_ptr_pos as usize;
            let end = start.saturating_add(bytes);
            if bytes > MAX_TITLE_INDEX || end > self.mmap.len() {
                bail!("Wikipedia title index points outside the archive");
            }
            return Ok(TitleIndex {
                bytes: Cow::Borrowed(&self.mmap[start..end]),
            });
        }
        bail!("Wikipedia archive has no title index")
    }

    fn article_at(&self, index: u32) -> anyhow::Result<Article> {
        if index >= self.header.article_count {
            bail!("Wikipedia entry {index} is outside the archive");
        }
        let offset = self.u64_at(self.header.url_ptr_pos + u64::from(index) * 8)?;
        self.read_dirent(offset, index)
    }

    fn read_dirent(&self, offset: u64, index: u32) -> anyhow::Result<Article> {
        let start = usize_offset(offset, self.mmap.len(), "directory entry")?;
        let end = (start + MAX_DIRENT).min(self.mmap.len());
        if end < start + 8 {
            bail!("Wikipedia directory entry is truncated");
        }
        let bytes = &self.mmap[start..end];
        let mime_id = u16_at(bytes, 0)?;
        let extra = bytes[2] as usize;
        let namespace = bytes[3] as char;
        let mut cursor = 8usize;
        let (redirect, cluster, blob) = if mime_id == REDIRECT_MIME {
            let target = u32_at(bytes, cursor)?;
            cursor += 4;
            (Some(target), 0, 0)
        } else if mime_id == LINK_TARGET_MIME || mime_id == DELETED_MIME {
            (None, 0, 0)
        } else {
            let cluster = u32_at(bytes, cursor)?;
            let blob = u32_at(bytes, cursor + 4)?;
            cursor += 8;
            (None, cluster, blob)
        };
        let (path, next) = cstring(bytes, cursor)?;
        let (mut title, next) = cstring(bytes, next)?;
        if title.is_empty() {
            title = path.clone();
        }
        if extra > 0 && next + extra > bytes.len() {
            bail!("Wikipedia directory entry parameters are truncated");
        }
        let mime = if redirect.is_some() || mime_id == LINK_TARGET_MIME || mime_id == DELETED_MIME {
            String::new()
        } else {
            self.mimes
                .get(mime_id as usize)
                .cloned()
                .unwrap_or_default()
        };
        Ok(Article {
            namespace,
            path,
            title,
            mime,
            index,
            redirect,
            cluster,
            blob,
        })
    }

    fn read_blob(&self, cluster: u32, blob: u32) -> anyhow::Result<Vec<u8>> {
        if let Some(range) = self.uncompressed_blob_range(cluster, blob)? {
            let len = range.end - range.start;
            if len > MAX_BLOB {
                bail!("Wikipedia article is larger than {MAX_BLOB} bytes");
            }
            return Ok(self.mmap[range.start..range.end].to_vec());
        }
        let (start, end) = self.cluster_bounds(cluster)?;
        let raw = &self.mmap[start..end];
        if raw.is_empty() {
            bail!("Wikipedia cluster {cluster} is empty");
        }
        let info = raw[0];
        let payload = match info & 0x0f {
            5 => decompress_zstd(&raw[1..])?,
            other => {
                bail!("Wikipedia cluster uses compression {other}, which this reader cannot open")
            }
        };
        copy_blob(&payload, (info & 0x10) != 0, blob)
    }

    /// Byte range of a blob in an uncompressed cluster, relative to the map.
    /// `Ok(None)` when the cluster is compressed.
    fn uncompressed_blob_range(
        &self,
        cluster: u32,
        blob: u32,
    ) -> anyhow::Result<Option<std::ops::Range<usize>>> {
        let (start, end) = self.cluster_bounds(cluster)?;
        if end <= start {
            bail!("Wikipedia cluster {cluster} is empty");
        }
        let info = self.mmap[start];
        if (info & 0x0f) != 0 && (info & 0x0f) != 1 {
            return Ok(None);
        }
        let extended = (info & 0x10) != 0;
        let base = start + 1;
        let payload_len = end - base;
        let (from, to) = blob_bounds(&self.mmap[base..end], extended, blob, payload_len)?;
        Ok(Some((base + from)..(base + to)))
    }

    fn cluster_bounds(&self, cluster: u32) -> anyhow::Result<(usize, usize)> {
        if cluster >= self.header.cluster_count {
            bail!("Wikipedia cluster {cluster} does not exist");
        }
        let start = self.u64_at(self.header.cluster_ptr_pos + u64::from(cluster) * 8)?;
        let end = if cluster + 1 < self.header.cluster_count {
            self.u64_at(self.header.cluster_ptr_pos + u64::from(cluster + 1) * 8)?
        } else if self.header.checksum_pos > start
            && (self.header.checksum_pos as usize) <= self.mmap.len()
        {
            self.header.checksum_pos
        } else {
            self.mmap.len() as u64
        };
        if end < start || (end as usize) > self.mmap.len() || (start as usize) > self.mmap.len() {
            bail!("Wikipedia cluster {cluster} points outside the archive");
        }
        let span = (end - start) as usize;
        if span > MAX_CLUSTER && (self.mmap[start as usize] & 0x0f) == 5 {
            bail!("Wikipedia cluster {cluster} is larger than {MAX_CLUSTER} bytes");
        }
        Ok((start as usize, end as usize))
    }

    fn lower_bound(
        &self,
        count: u32,
        mut is_before: impl FnMut(u32) -> anyhow::Result<bool>,
    ) -> anyhow::Result<u32> {
        let mut lo = 0u32;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if is_before(mid)? {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }

    fn u64_at(&self, offset: u64) -> anyhow::Result<u64> {
        let start = usize_offset(offset, self.mmap.len(), "table entry")?;
        if start + 8 > self.mmap.len() {
            bail!("Wikipedia table entry is truncated");
        }
        Ok(u64::from_le_bytes(
            self.mmap[start..start + 8].try_into().expect("8 bytes"),
        ))
    }
}

struct TitleIndex<'a> {
    bytes: Cow<'a, [u8]>,
}

impl TitleIndex<'_> {
    fn len(&self) -> u32 {
        (self.bytes.len() / 4) as u32
    }

    fn article_index(&self, slot: u32) -> anyhow::Result<u32> {
        let start = slot as usize * 4;
        let end = start + 4;
        if end > self.bytes.len() {
            bail!("Wikipedia title index is truncated");
        }
        Ok(u32::from_le_bytes(
            self.bytes[start..end].try_into().expect("4 bytes"),
        ))
    }
}

fn read_header(mmap: &Mmap) -> anyhow::Result<Header> {
    let magic = u32::from_le_bytes(mmap[0..4].try_into().expect("4 bytes"));
    if magic != MAGIC {
        bail!("not a ZIM archive");
    }
    let major = u16::from_le_bytes(mmap[4..6].try_into().expect("2 bytes"));
    if major != 5 && major != 6 {
        bail!("ZIM version {major} is not supported");
    }
    let article_count = u32::from_le_bytes(mmap[24..28].try_into().expect("4 bytes"));
    let cluster_count = u32::from_le_bytes(mmap[28..32].try_into().expect("4 bytes"));
    let url_ptr_pos = u64::from_le_bytes(mmap[32..40].try_into().expect("8 bytes"));
    let title_ptr_pos = u64::from_le_bytes(mmap[40..48].try_into().expect("8 bytes"));
    let cluster_ptr_pos = u64::from_le_bytes(mmap[48..56].try_into().expect("8 bytes"));
    let mime_list_pos = u64::from_le_bytes(mmap[56..64].try_into().expect("8 bytes"));
    let checksum_pos = u64::from_le_bytes(mmap[72..80].try_into().expect("8 bytes"));
    if article_count > 0 && cluster_count == 0 {
        bail!("ZIM archive lists articles but no clusters");
    }
    if cluster_count > article_count {
        bail!("ZIM cluster count exceeds its article count");
    }
    let header = Header {
        article_count,
        cluster_count,
        url_ptr_pos,
        title_ptr_pos,
        cluster_ptr_pos,
        mime_list_pos,
        checksum_pos,
    };
    let file_len = mmap.len() as u64;
    for (label, pos, bytes) in [
        ("URL index", url_ptr_pos, u64::from(article_count) * 8),
        (
            "cluster index",
            cluster_ptr_pos,
            u64::from(cluster_count) * 8,
        ),
    ] {
        if pos.saturating_add(bytes) > file_len {
            bail!("ZIM {label} points outside the archive");
        }
    }
    Ok(header)
}

fn read_mimes(mmap: &Mmap, header: &Header) -> anyhow::Result<Vec<String>> {
    let mut pos = usize_offset(header.mime_list_pos, mmap.len(), "MIME list")?;
    let limit = header
        .url_ptr_pos
        .min(header.cluster_ptr_pos)
        .min(mmap.len() as u64) as usize;
    let mut mimes = Vec::new();
    loop {
        if pos >= limit {
            bail!("ZIM MIME list did not end");
        }
        if mmap[pos] == 0 {
            break;
        }
        let rest = &mmap[pos..limit];
        let Some(end) = rest.iter().position(|byte| *byte == 0) else {
            bail!("ZIM MIME list is truncated");
        };
        mimes.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        pos += end + 1;
        if mimes.len() > 256 {
            bail!("ZIM MIME list is unreasonably long");
        }
    }
    Ok(mimes)
}

fn decompress_zstd(input: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut decoder = zstd::stream::Decoder::with_buffer(input).context("open zstd cluster")?;
    // A hostile frame must not reserve a multi-gigabyte window. 27 is 128 MiB,
    // larger than the clusters Kiwix writes and small enough to refuse a bomb.
    decoder.window_log_max(27).context("limit zstd window")?;
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = decoder.read(&mut buf).context("decompress zstd cluster")?;
        if read == 0 {
            break;
        }
        if out.len() + read > MAX_CLUSTER {
            bail!("Wikipedia cluster decompressed past {MAX_CLUSTER} bytes");
        }
        out.extend_from_slice(&buf[..read]);
    }
    Ok(out)
}

fn copy_blob(payload: &[u8], extended: bool, blob: u32) -> anyhow::Result<Vec<u8>> {
    let (from, to) = blob_bounds(payload, extended, blob, payload.len())?;
    let len = to - from;
    if len > MAX_BLOB {
        bail!("Wikipedia article is larger than {MAX_BLOB} bytes");
    }
    Ok(payload[from..to].to_vec())
}

/// Offsets are relative to `payload`. Returns the byte range of `blob`.
fn blob_bounds(
    payload: &[u8],
    extended: bool,
    blob: u32,
    payload_len: usize,
) -> anyhow::Result<(usize, usize)> {
    let width = if extended { 8 } else { 4 };
    if payload.len() < width {
        bail!("Wikipedia cluster offset table is truncated");
    }
    let first = read_offset(payload, 0, extended)?;
    if first < width || first % width != 0 || first > payload_len {
        bail!("Wikipedia cluster offset table is invalid");
    }
    let count = first / width;
    let blob = blob as usize;
    if blob + 1 >= count {
        bail!("Wikipedia blob {blob} is outside its cluster");
    }
    let start = read_offset(payload, blob * width, extended)?;
    let end = read_offset(payload, (blob + 1) * width, extended)?;
    if start > end || end > payload_len {
        bail!("Wikipedia blob offsets are out of order");
    }
    Ok((start, end))
}

fn read_offset(payload: &[u8], at: usize, extended: bool) -> anyhow::Result<usize> {
    if extended {
        if at + 8 > payload.len() {
            bail!("Wikipedia cluster offset is truncated");
        }
        Ok(u64::from_le_bytes(payload[at..at + 8].try_into().expect("8 bytes")) as usize)
    } else {
        if at + 4 > payload.len() {
            bail!("Wikipedia cluster offset is truncated");
        }
        Ok(u32::from_le_bytes(payload[at..at + 4].try_into().expect("4 bytes")) as usize)
    }
}

fn cstring(bytes: &[u8], start: usize) -> anyhow::Result<(String, usize)> {
    if start >= bytes.len() {
        bail!("Wikipedia directory entry is truncated");
    }
    let Some(end) = bytes[start..].iter().position(|byte| *byte == 0) else {
        bail!("Wikipedia directory entry string is truncated");
    };
    let text = String::from_utf8_lossy(&bytes[start..start + end]).into_owned();
    Ok((text, start + end + 1))
}

fn u16_at(bytes: &[u8], at: usize) -> anyhow::Result<u16> {
    if at + 2 > bytes.len() {
        bail!("Wikipedia directory entry is truncated");
    }
    Ok(u16::from_le_bytes(
        bytes[at..at + 2].try_into().expect("2 bytes"),
    ))
}

fn u32_at(bytes: &[u8], at: usize) -> anyhow::Result<u32> {
    if at + 4 > bytes.len() {
        bail!("Wikipedia directory entry is truncated");
    }
    Ok(u32::from_le_bytes(
        bytes[at..at + 4].try_into().expect("4 bytes"),
    ))
}

fn usize_offset(offset: u64, len: usize, what: &str) -> anyhow::Result<usize> {
    let Ok(offset) = usize::try_from(offset) else {
        bail!("Wikipedia {what} points outside the archive");
    };
    if offset >= len {
        bail!("Wikipedia {what} points outside the archive");
    }
    Ok(offset)
}

fn cmp_entry(ns: char, key: &str, target_ns: char, target: &str) -> std::cmp::Ordering {
    (ns, key).cmp(&(target_ns, target))
}

/// Plain text of one article. Wikipedia dumps store the full Vector page, so
/// the visible article (`mw-parser-output`) is kept and the surrounding chrome
/// is dropped.
pub fn article_text(bytes: &[u8], mime: &str) -> String {
    let mime = mime.to_ascii_lowercase();
    let raw = if mime.contains("iso-8859-1") || mime.contains("latin1") {
        bytes
            .iter()
            .map(|byte| char::from(*byte))
            .collect::<String>()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    let looks_html = mime.contains("html") || raw.trim_start().starts_with('<');
    if !looks_html {
        return tidy_plain(&raw);
    }
    let focused = extract_article_html(&raw).unwrap_or(raw);
    html_to_text(&focused)
}

fn extract_article_html(html: &str) -> Option<String> {
    for marker in ["mw-parser-output", "mw-content-text"] {
        if let Some(inner) = element_inner_at_marker(html, marker) {
            return Some(inner);
        }
    }
    None
}

pub(crate) fn element_inner_at_marker(html: &str, marker: &str) -> Option<String> {
    let at = html.find(marker)?;
    let start = html[..at].rfind('<')?;
    let tag = read_tag(&html[start..])?;
    if tag.self_closing {
        return None;
    }
    let inner_start = start + tag.consumed;
    let inner_end = matching_close(html, inner_start, &tag.name)?;
    Some(html[inner_start..inner_end].to_owned())
}

pub(crate) struct Tag {
    pub(crate) name: String,
    pub(crate) raw: String,
    pub(crate) closing: bool,
    pub(crate) self_closing: bool,
    pub(crate) consumed: usize,
}

pub(crate) fn read_tag(input: &str) -> Option<Tag> {
    let mut chars = input.char_indices().peekable();
    if chars.next()?.1 != '<' {
        return None;
    }
    let mut raw = String::from('<');
    let mut quote = None;
    let end = loop {
        let (index, ch) = chars.next()?;
        raw.push(ch);
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '>' => break index + ch.len_utf8(),
            _ => {}
        }
    };
    let body = raw[1..raw.len() - 1].trim();
    let self_closing = body.ends_with('/');
    let body = body.trim_end_matches('/').trim();
    let closing = body.starts_with('/');
    let name_src = body.trim_start_matches('/').trim();
    let name = name_src
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    Some(Tag {
        name,
        raw,
        closing,
        self_closing,
        consumed: end,
    })
}

pub(crate) fn matching_close(html: &str, from: usize, name: &str) -> Option<usize> {
    let mut depth = 1usize;
    let mut cursor = from;
    while cursor < html.len() {
        let rel = html[cursor..].find('<')?;
        let at = cursor + rel;
        let Some(tag) = read_tag(&html[at..]) else {
            cursor = at + 1;
            continue;
        };
        if tag.name == name && !tag.self_closing {
            if tag.closing {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            } else {
                depth += 1;
            }
        }
        cursor = at + tag.consumed;
    }
    None
}

fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut cursor = 0;
    while cursor < html.len() {
        let Some(rel) = html[cursor..].find(['<', '&']) else {
            out.push_str(&html[cursor..]);
            break;
        };
        let at = cursor + rel;
        out.push_str(&html[cursor..at]);
        if html[at..].starts_with('&') {
            let (ch, next) = decode_entity(&html[at..]);
            out.push(ch);
            cursor = at + next;
            continue;
        }
        let Some(tag) = read_tag(&html[at..]) else {
            out.push('<');
            cursor = at + 1;
            continue;
        };
        if !tag.closing
            && !tag.self_closing
            && is_skipped(&tag)
            && let Some(end) = matching_close(html, at + tag.consumed, &tag.name)
            && let Some(close) = read_tag(&html[end..])
        {
            cursor = end + close.consumed;
            push_break(&mut out);
            continue;
        }
        if !tag.closing && is_block(&tag.name) {
            push_break(&mut out);
        } else if !tag.closing && (tag.name == "td" || tag.name == "th") {
            if !out.ends_with('\n') && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str("| ");
        }
        cursor = at + tag.consumed;
    }
    tidy_plain(&out)
}

fn is_skipped(tag: &Tag) -> bool {
    matches!(tag.name.as_str(), "script" | "style" | "noscript" | "sup")
        || class_is_chrome(&tag.raw)
}

pub(crate) fn class_is_chrome(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    let Some(start) = lower.find("class=") else {
        return false;
    };
    let after = &lower[start + "class=".len()..];
    let quote = after.chars().next();
    let Some(quote) = quote else {
        return false;
    };
    if quote != '"' && quote != '\'' {
        return false;
    }
    let value = &after[quote.len_utf8()..];
    let Some(end) = value.find(quote) else {
        return false;
    };
    let class = &value[..end];
    const CHROME: &[&str] = &[
        "mw-editsection",
        "navbox",
        "reflist",
        "noprint",
        "sistersitebox",
        "catlinks",
        "mw-toc",
        "vector-toc",
        "mw-empty-elt",
    ];
    class
        .split_whitespace()
        .any(|token| CHROME.contains(&token))
}

pub(crate) fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "br"
            | "li"
            | "tr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "table"
            | "ul"
            | "ol"
            | "pre"
            | "hr"
            | "dd"
            | "dt"
            | "figcaption"
    )
}

pub(crate) fn push_break(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

pub(crate) fn decode_entity(input: &str) -> (char, usize) {
    let Some(end) = input.find(';') else {
        return ('&', 1);
    };
    if end > 16 {
        return ('&', 1);
    }
    let body = &input[1..end];
    let ch = if let Some(digits) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        char_from_u32(u32::from_str_radix(digits, 16).ok())
    } else if let Some(digits) = body.strip_prefix('#') {
        char_from_u32(digits.parse().ok())
    } else {
        match body {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            "nbsp" => ' ',
            "ndash" | "mdash" => '-',
            "hellip" => '…',
            _ => return ('&', 1),
        }
    };
    (ch, end + 1)
}

fn char_from_u32(value: Option<u32>) -> char {
    value.and_then(char::from_u32).unwrap_or(' ')
}

pub(crate) fn tidy_plain(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.replace('\r', "").lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            if lines.last().is_some_and(|last: &String| !last.is_empty()) {
                lines.push(String::new());
            }
        } else {
            lines.push(collapsed);
        }
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
pub(crate) fn write_fixture(path: &Path) -> anyhow::Result<()> {
    #[derive(Clone)]
    struct Item {
        ns: char,
        path: &'static str,
        title: &'static str,
        cluster: u32,
        blob: u32,
        redirect_path: Option<&'static str>,
        mime: u16,
    }
    let rust = b"<html><body><nav>Home</nav><script>secret()</script><h1>Rust</h1>\
<div id=\"mw-content-text\"><div class=\"mw-parser-output\"><p><b>Rust</b> is a language.</p>\
<span class=\"mw-editsection\">edit</span></div></div></body></html>";
    let rustacean =
        b"<html><body><div class=\"mw-parser-output\"><p>A rustacean.</p></div></body></html>";
    let quantum = b"<html><body><div class=\"mw-parser-output\"><p>Quantum mechanics studies matter.</p></div></body></html>";
    let meta = b"Sample Wikipedia";

    let mut items = vec![
        Item {
            ns: 'C',
            path: "QM",
            title: "QM",
            cluster: 0,
            blob: 0,
            redirect_path: Some("Quantum_mechanics"),
            mime: 0,
        },
        Item {
            ns: 'C',
            path: "Quantum_mechanics",
            title: "Quantum mechanics",
            cluster: 1,
            blob: 0,
            redirect_path: None,
            mime: 0,
        },
        Item {
            ns: 'C',
            path: "Rust",
            title: "Rust",
            cluster: 0,
            blob: 0,
            redirect_path: None,
            mime: 0,
        },
        Item {
            ns: 'C',
            path: "Rustacean",
            title: "Rustacean",
            cluster: 0,
            blob: 1,
            redirect_path: None,
            mime: 0,
        },
        Item {
            ns: 'M',
            path: "Title",
            title: "Title",
            cluster: 0,
            blob: 3,
            redirect_path: None,
            mime: 1,
        },
        Item {
            ns: 'X',
            path: "listing/titleOrdered/v1",
            title: "listing/titleOrdered/v1",
            cluster: 0,
            blob: 2,
            redirect_path: None,
            mime: 1,
        },
    ];
    items.sort_by(|left, right| (left.ns, left.path).cmp(&(right.ns, right.path)));
    let index_of = |path: &str, ns: char| -> u32 {
        items
            .iter()
            .position(|item| item.ns == ns && item.path == path)
            .unwrap() as u32
    };
    let mut title_slots: Vec<u32> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.ns == 'C')
        .map(|(index, _)| index as u32)
        .collect();
    title_slots.sort_by(|left, right| {
        let left = &items[*left as usize];
        let right = &items[*right as usize];
        (left.ns, left.title).cmp(&(right.ns, right.title))
    });
    let mut title_index = Vec::new();
    for slot in &title_slots {
        title_index.extend_from_slice(&slot.to_le_bytes());
    }

    let cluster0 = pack_cluster(
        &[
            rust.as_slice(),
            rustacean.as_slice(),
            title_index.as_slice(),
            meta,
        ],
        false,
    );
    let cluster1 = pack_cluster(&[quantum.as_slice()], true);
    let mime_list = b"text/html\0text/plain\0\0";
    let mut buf = vec![0u8; 80 + mime_list.len()];
    buf[80..80 + mime_list.len()].copy_from_slice(mime_list);

    let mut dirent_offsets = Vec::new();
    for item in &items {
        dirent_offsets.push(buf.len() as u64);
        let redirect = item.redirect_path.map(|path| index_of(path, 'C'));
        buf.extend(encode_dirent(
            item.ns,
            item.path,
            item.title,
            item.mime,
            item.cluster,
            item.blob,
            redirect,
        ));
    }
    let url_ptr = buf.len() as u64;
    for offset in &dirent_offsets {
        buf.extend_from_slice(&offset.to_le_bytes());
    }
    let cluster_ptr = buf.len() as u64;
    buf.extend_from_slice(&0u64.to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes());
    let cluster0_at = buf.len() as u64;
    buf.extend_from_slice(&cluster0);
    let cluster1_at = buf.len() as u64;
    buf.extend_from_slice(&cluster1);
    let checksum_at = buf.len() as u64;
    buf.extend_from_slice(&[0u8; 16]);

    buf[cluster_ptr as usize..cluster_ptr as usize + 8].copy_from_slice(&cluster0_at.to_le_bytes());
    buf[cluster_ptr as usize + 8..cluster_ptr as usize + 16]
        .copy_from_slice(&cluster1_at.to_le_bytes());
    buf[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    buf[4..6].copy_from_slice(&6u16.to_le_bytes());
    buf[6..8].copy_from_slice(&3u16.to_le_bytes());
    buf[24..28].copy_from_slice(&(items.len() as u32).to_le_bytes());
    buf[28..32].copy_from_slice(&2u32.to_le_bytes());
    buf[32..40].copy_from_slice(&url_ptr.to_le_bytes());
    buf[40..48].copy_from_slice(&u64::MAX.to_le_bytes());
    buf[48..56].copy_from_slice(&cluster_ptr.to_le_bytes());
    buf[56..64].copy_from_slice(&80u64.to_le_bytes());
    buf[64..68].copy_from_slice(&index_of("Rust", 'C').to_le_bytes());
    buf[68..72].copy_from_slice(&u32::MAX.to_le_bytes());
    buf[72..80].copy_from_slice(&checksum_at.to_le_bytes());
    std::fs::write(path, buf)?;
    Ok(())
}

#[cfg(test)]
fn encode_dirent(
    ns: char,
    path: &str,
    title: &str,
    mime: u16,
    cluster: u32,
    blob: u32,
    redirect: Option<u32>,
) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(target) = redirect {
        out.extend_from_slice(&REDIRECT_MIME.to_le_bytes());
        out.push(0);
        out.push(ns as u8);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&target.to_le_bytes());
    } else {
        out.extend_from_slice(&mime.to_le_bytes());
        out.push(0);
        out.push(ns as u8);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&cluster.to_le_bytes());
        out.extend_from_slice(&blob.to_le_bytes());
    }
    out.extend_from_slice(path.as_bytes());
    out.push(0);
    if title != path {
        out.extend_from_slice(title.as_bytes());
    }
    out.push(0);
    out
}

#[cfg(test)]
fn pack_cluster(blobs: &[&[u8]], zstd_compress: bool) -> Vec<u8> {
    let table = (blobs.len() + 1) * 4;
    let mut offsets = vec![table as u32];
    for blob in blobs {
        let next = offsets.last().copied().unwrap_or(0) + blob.len() as u32;
        offsets.push(next);
    }
    let mut payload = Vec::new();
    for offset in offsets {
        payload.extend_from_slice(&offset.to_le_bytes());
    }
    for blob in blobs {
        payload.extend_from_slice(blob);
    }
    if !zstd_compress {
        let mut out = vec![1u8];
        out.extend(payload);
        return out;
    }
    let compressed = zstd::bulk::compress(&payload, 3).expect("compress fixture cluster");
    let mut out = vec![5u8];
    out.extend(compressed);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_titles_redirects_and_article_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.zim");
        write_fixture(&path).unwrap();
        let zim = Zim::open(&path).unwrap();

        let rust = zim.find_url('C', "Rust").unwrap().unwrap();
        let (resolved, bytes) = zim.read(&rust).unwrap();
        assert_eq!(resolved.title, "Rust");
        let text = article_text(&bytes, &resolved.mime);
        assert!(text.contains("Rust is a language."), "{text}");
        assert!(!text.contains("Home"), "{text}");
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("edit"), "{text}");

        let alias = zim.find_url('C', "QM").unwrap().unwrap();
        assert!(alias.is_redirect());
        let (target, bytes) = zim.read(&alias).unwrap();
        assert_eq!(target.path, "Quantum_mechanics");
        let text = article_text(&bytes, &target.mime);
        assert!(text.contains("studies matter"), "{text}");

        let prefix = zim.title_prefix('C', "Rust", 8).unwrap();
        let titles: Vec<_> = prefix
            .iter()
            .map(|article| article.title.as_str())
            .collect();
        assert_eq!(titles, ["Rust", "Rustacean"]);

        let meta = zim.find_url('M', "Title").unwrap().unwrap();
        let (_, bytes) = zim.read(&meta).unwrap();
        assert_eq!(article_text(&bytes, &meta.mime), "Sample Wikipedia");
        assert!(zim.title_prefix('C', "Title", 4).unwrap().is_empty());
    }

    #[test]
    fn html_entities_and_tables_become_text() {
        let html = "<div class=\"mw-parser-output\"><p>Tom &amp; Jerry&nbsp;&#39;s</p>\
<table><tr><td>A</td><td>B</td></tr></table></div>";
        let text = article_text(html.as_bytes(), "text/html");
        assert!(text.contains("Tom & Jerry 's"), "{text}");
        assert!(text.contains("| A") || text.contains("A"), "{text}");
        assert!(text.contains("B"), "{text}");
    }

    #[test]
    fn reads_a_real_kiwix_wikipedia_zim() {
        let Ok(path) = std::env::var("BRAZIER_ZIM") else {
            return;
        };
        let zim = Zim::open(Path::new(&path)).unwrap();
        let main = zim.find_url('C', "Main_Page").unwrap().expect("main page");
        let (article, bytes) = zim.read(&main).unwrap();
        let text = article_text(&bytes, &article.mime);
        assert!(!text.is_empty(), "resolved article had no text");
        assert!(
            bytes.starts_with(b"<!DOCTYPE html") || bytes.starts_with(b"<html") || !text.is_empty()
        );
        let hits = zim.title_prefix('C', &article.title, 3).unwrap();
        assert!(
            hits.iter().any(|hit| hit.title == article.title),
            "title index did not contain {}",
            article.title
        );
    }
}
