//! Read metadata keys from GGUF files without loading model weights into memory.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const GGUF_TYPE_UINT8: u32 = 0;
const GGUF_TYPE_INT8: u32 = 1;
const GGUF_TYPE_UINT16: u32 = 2;
const GGUF_TYPE_INT16: u32 = 3;
const GGUF_TYPE_UINT32: u32 = 4;
const GGUF_TYPE_INT32: u32 = 5;
const GGUF_TYPE_FLOAT32: u32 = 6;
const GGUF_TYPE_BOOL: u32 = 7;
/// GGUF value type for a UTF-8 string.
const GGUF_TYPE_STRING: u32 = 8;
/// GGUF value type for a homogeneous array.
const GGUF_TYPE_ARRAY: u32 = 9;
const GGUF_TYPE_UINT64: u32 = 10;
const GGUF_TYPE_INT64: u32 = 11;
const GGUF_TYPE_FLOAT64: u32 = 12;

/// Maximum bytes we will load for a single string metadata value.
const MAX_STRING_BYTES: usize = 2 * 1024 * 1024;
const MAX_METADATA_COUNT: u64 = 100_000;
const MAX_TENSOR_COUNT: u64 = 2_000_000;
const MAX_TENSOR_DIMS: u32 = 4;

/// The tensor names and byte lengths found in one or more GGUF shards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TensorLayout {
    pub tensors: Vec<TensorInfo>,
    pub block_count: Option<u32>,
    /// Attention heads per layer; the most of any layer when they differ.
    pub head_count: Option<u32>,
}

/// One tensor's GGUF name and byte length derived from neighboring offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TensorInfo {
    pub name: String,
    pub bytes: u64,
}

/// Read each tensor's on-disk byte span without loading tensor data.
///
/// Split GGUFs are read as a set when `path` uses the `-NNNNN-of-NNNNN.gguf`
/// naming convention. Tensor sizes come from their offsets in each shard,
/// rather than from a quantization type table.
pub fn read_tensor_layout(path: &Path) -> anyhow::Result<TensorLayout> {
    let shards = shard_paths(path)?;
    let mut tensors = Vec::new();
    let mut block_count = None;
    let mut head_count = None;
    for (index, shard) in shards.iter().enumerate() {
        let mut layout = read_single_tensor_layout(shard)?;
        if index == 0 {
            block_count = layout.block_count;
            head_count = layout.head_count;
        }
        tensors.append(&mut layout.tensors);
    }
    Ok(TensorLayout {
        tensors,
        block_count,
        head_count,
    })
}

fn shard_paths(path: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(vec![path.to_owned()]);
    };
    let Some((prefix, shard, total)) = parse_shard_name(name) else {
        return Ok(vec![path.to_owned()]);
    };
    anyhow::ensure!(
        shard > 0 && total > 0 && shard <= total,
        "invalid GGUF shard filename {}",
        path.display()
    );
    let mut paths = Vec::with_capacity(total as usize);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    for index in 1..=total {
        let shard_path = parent.join(format!("{prefix}-{index:05}-of-{total:05}.gguf"));
        anyhow::ensure!(
            shard_path.is_file(),
            "missing GGUF shard {}",
            shard_path.display()
        );
        paths.push(shard_path);
    }
    Ok(paths)
}

fn parse_shard_name(name: &str) -> Option<(&str, u32, u32)> {
    let stem = name.strip_suffix(".gguf")?;
    let (numbered_prefix, total) = stem.rsplit_once("-of-")?;
    let (prefix, shard) = numbered_prefix.rsplit_once('-')?;
    if shard.len() != 5 || total.len() != 5 {
        return None;
    }
    Some((prefix, shard.parse().ok()?, total.parse().ok()?))
}

fn read_single_tensor_layout(path: &Path) -> anyhow::Result<TensorLayout> {
    let mut file =
        File::open(path).map_err(|error| anyhow::anyhow!("open {}: {error}", path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|error| anyhow::anyhow!("stat {}: {error}", path.display()))?
        .len();
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|error| anyhow::anyhow!("read GGUF magic: {error}"))?;
    anyhow::ensure!(&magic == b"GGUF", "{} is not a GGUF file", path.display());
    let version = read_u32(&mut file)?;
    anyhow::ensure!(
        (1..=3).contains(&version),
        "unsupported GGUF version {version}"
    );
    let tensor_count = read_u64(&mut file)?;
    let kv_count = read_u64(&mut file)?;
    anyhow::ensure!(
        tensor_count <= MAX_TENSOR_COUNT,
        "GGUF tensor count exceeds {MAX_TENSOR_COUNT}"
    );
    anyhow::ensure!(
        kv_count <= MAX_METADATA_COUNT,
        "GGUF metadata count exceeds {MAX_METADATA_COUNT}"
    );

    let mut architecture = None;
    let mut block_counts = Vec::new();
    let mut head_counts = Vec::new();
    let mut alignment = 32u64;
    for _ in 0..kv_count {
        let key = read_string(&mut file)?;
        let value_type = read_u32(&mut file)?;
        match key.as_str() {
            "general.architecture" if value_type == GGUF_TYPE_STRING => {
                architecture = Some(read_string(&mut file)?);
            }
            "general.alignment" => {
                if let Some(value) = read_unsigned_value(&mut file, value_type)? {
                    anyhow::ensure!(value > 0, "GGUF alignment must be greater than zero");
                    alignment = value;
                }
            }
            _ if key.ends_with(".block_count") => {
                block_counts.push((
                    key,
                    read_unsigned_value(&mut file, value_type)?
                        .and_then(|value| u32::try_from(value).ok()),
                ));
            }
            _ if key.ends_with(".attention.head_count") => {
                head_counts.push((key, read_largest_count(&mut file, value_type)?));
            }
            _ => skip_value(&mut file, value_type)?,
        }
    }

    let mut tensors = Vec::with_capacity(tensor_count as usize);
    for _ in 0..tensor_count {
        let name = read_string(&mut file)?;
        let dimensions = read_u32(&mut file)?;
        anyhow::ensure!(
            dimensions <= MAX_TENSOR_DIMS,
            "GGUF tensor has more than {MAX_TENSOR_DIMS} dimensions"
        );
        for _ in 0..dimensions {
            let _dimension = read_u64(&mut file)?;
        }
        let _tensor_type = read_u32(&mut file)?;
        let offset = read_u64(&mut file)?;
        tensors.push((name, offset));
    }
    let info_end = file
        .stream_position()
        .map_err(|error| anyhow::anyhow!("locate GGUF tensor data: {error}"))?;
    // A metadata-only split can end immediately after the last key. There
    // is no tensor data to align, but the metadata must still fit.
    let remainder = if tensor_count == 0 {
        0
    } else {
        info_end % alignment
    };
    let padding = if remainder == 0 {
        0
    } else {
        alignment - remainder
    };
    let data_start = info_end
        .checked_add(padding)
        .ok_or_else(|| anyhow::anyhow!("GGUF tensor data offset overflow"))?;
    anyhow::ensure!(
        data_start <= file_len,
        "GGUF tensor data starts past the end of the file"
    );
    let block_count = architecture.as_ref().and_then(|architecture| {
        block_counts
            .into_iter()
            .find(|(key, _)| key == &format!("{architecture}.block_count"))
            .and_then(|(_, value)| value)
    });
    let head_count = architecture.as_ref().and_then(|architecture| {
        head_counts
            .into_iter()
            .find(|(key, _)| key == &format!("{architecture}.attention.head_count"))
            .and_then(|(_, value)| value)
    });

    tensors.sort_by_key(|(_, offset)| *offset);
    let data_len = file_len - data_start;
    let mut result = Vec::with_capacity(tensors.len());
    for (index, (name, offset)) in tensors.iter().enumerate() {
        anyhow::ensure!(
            *offset <= data_len,
            "GGUF tensor offset runs past the end of the file"
        );
        let end = tensors
            .get(index + 1)
            .map(|(_, next_offset)| *next_offset)
            .unwrap_or(data_len);
        anyhow::ensure!(end >= *offset, "GGUF tensor offsets are not ordered");
        result.push(TensorInfo {
            name: name.clone(),
            bytes: end - offset,
        });
    }
    Ok(TensorLayout {
        tensors: result,
        block_count,
        head_count,
    })
}

/// A count stored once, or as an array with one entry per layer.
fn read_largest_count(file: &mut File, value_type: u32) -> anyhow::Result<Option<u32>> {
    if value_type != GGUF_TYPE_ARRAY {
        return Ok(
            read_unsigned_value(file, value_type)?.and_then(|value| u32::try_from(value).ok())
        );
    }
    let element_type = read_u32(file)?;
    let count = read_u64(file)?;
    anyhow::ensure!(
        count <= MAX_METADATA_COUNT,
        "GGUF per-layer count exceeds {MAX_METADATA_COUNT}"
    );
    let mut largest = None;
    for _ in 0..count {
        // Converters write these as signed or unsigned; a count is never negative.
        let value = if element_type == GGUF_TYPE_INT32 {
            u32::try_from(read_u32(file)? as i32).ok()
        } else {
            read_unsigned_value(file, element_type)?.and_then(|value| u32::try_from(value).ok())
        };
        largest = largest.max(value);
    }
    Ok(largest)
}

fn read_unsigned_value(file: &mut File, value_type: u32) -> anyhow::Result<Option<u64>> {
    match value_type {
        GGUF_TYPE_UINT8 => Ok(Some(read_u8(file)? as u64)),
        GGUF_TYPE_UINT16 => Ok(Some(read_u16(file)? as u64)),
        GGUF_TYPE_UINT32 => Ok(Some(read_u32(file)? as u64)),
        GGUF_TYPE_UINT64 => Ok(Some(read_u64(file)?)),
        _ => {
            skip_value(file, value_type)?;
            Ok(None)
        }
    }
}

/// Read a string metadata value from a GGUF file.
///
/// Returns `Ok(None)` when the key is missing or not a string. Walks the
/// metadata section from the start of the file so large templates still work
/// without loading the whole GGUF into memory.
pub fn read_string_kv(path: &Path, key: &str) -> anyhow::Result<Option<String>> {
    let (mut file, kv_count) = open_metadata(path)?;
    for _ in 0..kv_count {
        let entry_key = read_string(&mut file)?;
        let value_type = read_u32(&mut file)?;
        if entry_key == key {
            return match value_type {
                GGUF_TYPE_STRING => Ok(Some(read_string(&mut file)?)),
                _ => Ok(None),
            };
        }
        skip_value(&mut file, value_type)?;
    }
    Ok(None)
}

/// Read an unsigned integer metadata value from a GGUF file.
///
/// GGUF converters normally encode context length as `uint32`, but accepting
/// all unsigned widths makes this tolerant of otherwise valid converters.
/// Returns `Ok(None)` when the key is missing or has another value type.
pub fn read_unsigned_kv(path: &Path, key: &str) -> anyhow::Result<Option<u64>> {
    let (mut file, kv_count) = open_metadata(path)?;
    for _ in 0..kv_count {
        let entry_key = read_string(&mut file)?;
        let value_type = read_u32(&mut file)?;
        if entry_key == key {
            return match value_type {
                GGUF_TYPE_UINT8 => Ok(Some(read_u8(&mut file)? as u64)),
                GGUF_TYPE_UINT16 => Ok(Some(read_u16(&mut file)? as u64)),
                GGUF_TYPE_UINT32 => Ok(Some(read_u32(&mut file)? as u64)),
                GGUF_TYPE_UINT64 => Ok(Some(read_u64(&mut file)?)),
                _ => Ok(None),
            };
        }
        skip_value(&mut file, value_type)?;
    }
    Ok(None)
}

/// Model-native context length advertised by a GGUF's architecture metadata.
///
/// The GGUF convention stores the architecture in `general.architecture` and
/// its context window in `<architecture>.context_length`.
pub fn read_context_length(path: &Path) -> anyhow::Result<Option<u64>> {
    let Some(architecture) = read_string_kv(path, "general.architecture")? else {
        return Ok(None);
    };
    read_unsigned_kv(path, &format!("{architecture}.context_length"))
}

/// Chat template Jinja source embedded in a GGUF, when present.
pub fn read_chat_template(path: &Path) -> anyhow::Result<Option<String>> {
    // Most instruct GGUFs use tokenizer.chat_template; a few older converters
    // nested it under tokenizer.ggml.*.
    for key in [
        "tokenizer.chat_template",
        "tokenizer.ggml.chat_template",
        "chat_template",
    ] {
        if let Some(template) = read_string_kv(path, key)? {
            return Ok(Some(template));
        }
    }
    Ok(None)
}

fn open_metadata(path: &Path) -> anyhow::Result<(File, u64)> {
    let mut file =
        File::open(path).map_err(|error| anyhow::anyhow!("open {}: {error}", path.display()))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|error| anyhow::anyhow!("read GGUF magic: {error}"))?;
    anyhow::ensure!(&magic == b"GGUF", "{} is not a GGUF file", path.display());
    let version = read_u32(&mut file)?;
    anyhow::ensure!(
        (1..=3).contains(&version),
        "unsupported GGUF version {version}"
    );
    let _tensor_count = read_u64(&mut file)?;
    let kv_count = read_u64(&mut file)?;
    Ok((file, kv_count))
}

fn read_u8(file: &mut File) -> anyhow::Result<u8> {
    let mut buf = [0u8; 1];
    file.read_exact(&mut buf)
        .map_err(|error| anyhow::anyhow!("read u8: {error}"))?;
    Ok(buf[0])
}

fn read_u16(file: &mut File) -> anyhow::Result<u16> {
    let mut buf = [0u8; 2];
    file.read_exact(&mut buf)
        .map_err(|error| anyhow::anyhow!("read u16: {error}"))?;
    Ok(u16::from_le_bytes(buf))
}

fn read_u32(file: &mut File) -> anyhow::Result<u32> {
    let mut buf = [0u8; 4];
    file.read_exact(&mut buf)
        .map_err(|error| anyhow::anyhow!("read u32: {error}"))?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64(file: &mut File) -> anyhow::Result<u64> {
    let mut buf = [0u8; 8];
    file.read_exact(&mut buf)
        .map_err(|error| anyhow::anyhow!("read u64: {error}"))?;
    Ok(u64::from_le_bytes(buf))
}

fn read_string(file: &mut File) -> anyhow::Result<String> {
    let length = usize::try_from(read_u64(file)?)
        .map_err(|_| anyhow::anyhow!("GGUF string length does not fit in memory"))?;
    anyhow::ensure!(
        length <= MAX_STRING_BYTES,
        "GGUF string exceeds {MAX_STRING_BYTES} bytes"
    );
    let mut buf = vec![0u8; length];
    if length > 0 {
        file.read_exact(&mut buf)
            .map_err(|error| anyhow::anyhow!("read string: {error}"))?;
    }
    String::from_utf8(buf).map_err(|error| anyhow::anyhow!("GGUF string is not UTF-8: {error}"))
}

/// Byte width of a fixed-size scalar value type.
fn scalar_size(value_type: u32) -> Option<u64> {
    match value_type {
        GGUF_TYPE_UINT8 | GGUF_TYPE_INT8 | GGUF_TYPE_BOOL => Some(1),
        GGUF_TYPE_UINT16 | GGUF_TYPE_INT16 => Some(2),
        GGUF_TYPE_UINT32 | GGUF_TYPE_INT32 | GGUF_TYPE_FLOAT32 => Some(4),
        GGUF_TYPE_UINT64 | GGUF_TYPE_INT64 | GGUF_TYPE_FLOAT64 => Some(8),
        _ => None,
    }
}

fn skip_string(file: &mut File) -> anyhow::Result<()> {
    let length = read_u64(file)?;
    skip_bytes(file, length, "string")
}

fn skip_value(file: &mut File, value_type: u32) -> anyhow::Result<()> {
    if let Some(size) = scalar_size(value_type) {
        return skip_bytes(file, size, "value");
    }
    match value_type {
        GGUF_TYPE_STRING => skip_string(file),
        GGUF_TYPE_ARRAY => {
            let element_type = read_u32(file)?;
            let count = read_u64(file)?;
            // The element count comes from the file. Scalars are skipped with
            // one seek so a corrupt count cannot spin for 2^64 iterations, and
            // nested arrays (which llama.cpp does not read either) are refused
            // rather than recursed into without bound.
            if let Some(size) = scalar_size(element_type) {
                let bytes = count
                    .checked_mul(size)
                    .ok_or_else(|| anyhow::anyhow!("GGUF array is too large to seek past"))?;
                return skip_bytes(file, bytes, "array");
            }
            anyhow::ensure!(
                element_type == GGUF_TYPE_STRING,
                "unsupported GGUF array element type {element_type}"
            );
            let end = file
                .metadata()
                .map_err(|error| anyhow::anyhow!("stat GGUF: {error}"))?
                .len();
            for _ in 0..count {
                skip_string(file)?;
                let position = file
                    .stream_position()
                    .map_err(|error| anyhow::anyhow!("locate GGUF array: {error}"))?;
                anyhow::ensure!(
                    position <= end,
                    "GGUF string array runs past the end of file"
                );
            }
            Ok(())
        }
        other => anyhow::bail!("unsupported GGUF value type {other}"),
    }
}

fn skip_bytes(file: &mut File, length: u64, kind: &str) -> anyhow::Result<()> {
    let offset = i64::try_from(length)
        .map_err(|_| anyhow::anyhow!("GGUF {kind} is too large to seek past"))?;
    file.seek(SeekFrom::Current(offset))
        .map_err(|error| anyhow::anyhow!("skip {kind}: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    fn write_string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn write_gguf(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GGUF");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        for (key, value) in entries {
            write_string(&mut out, key);
            out.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
            write_string(&mut out, value);
        }
        out
    }

    fn write_gguf_with_context(architecture: &str, context_length: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GGUF");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&2u64.to_le_bytes());
        write_string(&mut out, "general.architecture");
        out.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        write_string(&mut out, architecture);
        write_string(&mut out, &format!("{architecture}.context_length"));
        out.extend_from_slice(&GGUF_TYPE_UINT32.to_le_bytes());
        out.extend_from_slice(&context_length.to_le_bytes());
        out
    }

    fn write_tensor_gguf(block_count: u32, tensors: &[(&str, u64)], data_bytes: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GGUF");
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
        out.extend_from_slice(&2u64.to_le_bytes());
        write_string(&mut out, "general.architecture");
        out.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        write_string(&mut out, "llama");
        write_string(&mut out, "llama.block_count");
        out.extend_from_slice(&GGUF_TYPE_UINT32.to_le_bytes());
        out.extend_from_slice(&block_count.to_le_bytes());
        for (name, offset) in tensors {
            write_string(&mut out, name);
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&GGUF_TYPE_UINT8.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
        }
        let aligned = out.len().div_ceil(32) * 32;
        out.resize(aligned + data_bytes, 0);
        out
    }

    #[test]
    fn reads_chat_template_string() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let bytes = write_gguf(&[
            ("general.architecture", "qwen3"),
            ("tokenizer.chat_template", "{% raw %}hello{% endraw %}"),
        ]);
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        assert_eq!(
            read_chat_template(&path).unwrap().as_deref(),
            Some("{% raw %}hello{% endraw %}")
        );
    }
    #[test]
    fn reads_attention_heads_stored_once_or_per_layer() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let words = |values: &[u32]| {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect::<Vec<_>>()
        };
        for value in [
            words(&[GGUF_TYPE_UINT32, 24]),
            // Type, element type, 64-bit length, then one entry per layer.
            words(&[GGUF_TYPE_ARRAY, GGUF_TYPE_INT32, 3, 0, 0, 24, 8]),
        ] {
            let mut out = Vec::new();
            out.extend_from_slice(b"GGUF");
            out.extend_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&0u64.to_le_bytes());
            out.extend_from_slice(&2u64.to_le_bytes());
            write_string(&mut out, "general.architecture");
            out.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
            write_string(&mut out, "llama");
            write_string(&mut out, "llama.attention.head_count");
            out.extend_from_slice(&value);
            File::create(&path).unwrap().write_all(&out).unwrap();
            assert_eq!(read_tensor_layout(&path).unwrap().head_count, Some(24));
        }
    }

    #[test]
    fn missing_key_returns_none() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let bytes = write_gguf(&[("general.architecture", "llama")]);
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        assert_eq!(read_chat_template(&path).unwrap(), None);
    }

    #[test]
    fn reads_architecture_context_length() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let bytes = write_gguf_with_context("qwen2", 98_304);
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        assert_eq!(read_context_length(&path).unwrap(), Some(98_304));
    }

    #[test]
    fn reads_tensor_layout_from_offsets_and_default_alignment() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let bytes = write_tensor_gguf(
            4,
            &[
                ("blk.0.ffn_up_exps.weight", 0),
                ("token_embd.weight", 48),
                ("blk.0.attn_q.weight", 16),
            ],
            64,
        );
        File::create(&path).unwrap().write_all(&bytes).unwrap();

        let layout = read_tensor_layout(&path).unwrap();
        assert_eq!(layout.block_count, Some(4));
        assert_eq!(
            layout.tensors,
            [
                TensorInfo {
                    name: "blk.0.ffn_up_exps.weight".into(),
                    bytes: 16,
                },
                TensorInfo {
                    name: "blk.0.attn_q.weight".into(),
                    bytes: 32,
                },
                TensorInfo {
                    name: "token_embd.weight".into(),
                    bytes: 16,
                },
            ]
        );
    }

    #[test]
    fn unpadded_metadata_shard_preserves_block_count_and_later_experts() {
        let dir = tempdir().unwrap();
        let first = dir.path().join("model-00001-of-00002.gguf");
        let second = dir.path().join("model-00002-of-00002.gguf");
        let mut header = write_tensor_gguf(40, &[], 0);
        header.truncate(header.len() - 1);
        std::fs::write(&first, header).unwrap();
        std::fs::write(
            second,
            write_tensor_gguf(0, &[("blk.1.ffn_up_exps.weight", 0)], 64),
        )
        .unwrap();
        let layout = read_tensor_layout(&first).unwrap();
        assert_eq!(layout.block_count, Some(40));
        assert_eq!(layout.tensors[0].bytes, 64);
    }

    #[test]
    fn reads_and_merges_every_tensor_shard() {
        let dir = tempdir().unwrap();
        let first = dir.path().join("model-00001-of-00002.gguf");
        let second = dir.path().join("model-00002-of-00002.gguf");
        File::create(&first)
            .unwrap()
            .write_all(&write_tensor_gguf(
                8,
                &[("blk.0.attn_q.weight", 0), ("blk.0.ffn_up_exps.weight", 16)],
                32,
            ))
            .unwrap();
        File::create(&second)
            .unwrap()
            .write_all(&write_tensor_gguf(
                99,
                &[("blk.1.attn_q.weight", 0), ("token_embd.weight", 24)],
                40,
            ))
            .unwrap();

        let layout = read_tensor_layout(&second).unwrap();
        assert_eq!(layout.block_count, Some(8));
        assert_eq!(
            layout
                .tensors
                .iter()
                .map(|tensor| (tensor.name.as_str(), tensor.bytes))
                .collect::<Vec<_>>(),
            [
                ("blk.0.attn_q.weight", 16),
                ("blk.0.ffn_up_exps.weight", 16),
                ("blk.1.attn_q.weight", 24),
                ("token_embd.weight", 16),
            ]
        );
    }

    fn array_header(key: &str, element_type: u32, count: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GGUF");
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&2u64.to_le_bytes());
        write_string(&mut bytes, key);
        bytes.extend_from_slice(&GGUF_TYPE_ARRAY.to_le_bytes());
        bytes.extend_from_slice(&element_type.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes
    }

    #[test]
    fn skips_arrays_before_the_wanted_key() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let mut bytes = array_header("tokenizer.ggml.token_type", GGUF_TYPE_INT32, 3);
        bytes.extend_from_slice(&[0u8; 12]);
        write_string(&mut bytes, "wanted");
        bytes.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        write_string(&mut bytes, "value");
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        assert_eq!(
            read_string_kv(&path, "wanted").unwrap().as_deref(),
            Some("value")
        );
    }

    #[test]
    fn a_corrupt_array_count_fails_instead_of_spinning() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        for element_type in [GGUF_TYPE_UINT8, GGUF_TYPE_STRING] {
            let bytes = array_header("ignored", element_type, u64::MAX / 16);
            File::create(&path).unwrap().write_all(&bytes).unwrap();
            assert!(read_string_kv(&path, "wanted").is_err());
        }
    }

    #[test]
    fn deeply_nested_arrays_are_refused_without_recursing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let mut bytes = array_header("ignored", GGUF_TYPE_ARRAY, 1);
        for _ in 0..200_000 {
            bytes.extend_from_slice(&GGUF_TYPE_ARRAY.to_le_bytes());
            bytes.extend_from_slice(&1u64.to_le_bytes());
        }
        File::create(&path).unwrap().write_all(&bytes).unwrap();
        let error = read_string_kv(&path, "wanted").unwrap_err();
        assert!(error.to_string().contains("array element type"));
    }

    #[test]
    fn rejects_unseekable_string_lengths() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GGUF");
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&2u64.to_le_bytes());
        write_string(&mut bytes, "ignored");
        bytes.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        File::create(&path).unwrap().write_all(&bytes).unwrap();

        let error = read_string_kv(&path, "wanted").unwrap_err();
        assert!(error.to_string().contains("too large to seek past"));
    }
}
