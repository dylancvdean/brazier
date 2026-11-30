//! Turning a built pack into what a registry serves: a compressed file, its
//! entry, and the index that lists every entry.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, ensure};
use brazier_knowledge::pack;
use brazier_knowledge::registry::{PackFile, RegistryIndex, RegistryPack};
use clap::Args;
use sha2::{Digest, Sha256};

const ENTRY_SUFFIX: &str = ".entry.json";

#[derive(Args)]
pub struct PublishArgs {
    /// A pack built with `brazier-pack build`.
    pub pack: PathBuf,
    /// Directory to write the compressed pack and its entry into.
    #[arg(long)]
    pub out: PathBuf,
    /// Address the files will be served from. Without it the entry holds a
    /// path relative to the index, which works wherever the directory is hosted.
    #[arg(long)]
    pub base_url: Option<String>,
    /// zstd level, 1 to 22.
    #[arg(long, default_value_t = 19)]
    pub level: i32,
}

#[derive(Args)]
pub struct IndexArgs {
    /// Directory holding the `*.entry.json` files written by `publish`.
    pub dir: PathBuf,
    /// When the index was made, RFC 3339. Passed in so a rebuild is identical.
    #[arg(long)]
    pub generated_at: String,
    /// Where to write the index; `index.json` in the directory by default.
    #[arg(long)]
    pub out: Option<PathBuf>,
}

fn sha256_file(path: &Path) -> anyhow::Result<(String, u64)> {
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    let digest = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((digest, total))
}

pub fn publish(args: &PublishArgs) -> anyhow::Result<PathBuf> {
    let meta = pack::read_meta(&args.pack)?;
    let counts = pack::read_counts(&args.pack)?;
    // Both become part of file names, and the pack may not be one we built.
    ensure!(
        pack::valid_id(&meta.id) && pack::valid_version(&meta.version),
        "the pack's id `{}` or version `{}` is not valid",
        meta.id,
        meta.version
    );
    ensure!(
        !meta.id.starts_with(pack::LOCAL_ID_PREFIX),
        "ids starting `{}` are reserved for local imports and cannot be published",
        pack::LOCAL_ID_PREFIX
    );
    ensure!((1..=22).contains(&args.level), "--level is 1 to 22");
    std::fs::create_dir_all(&args.out).with_context(|| format!("create {}", args.out.display()))?;
    let name = format!("{}-{}.{}.zst", meta.id, meta.version, pack::EXTENSION);
    let compressed = args.out.join(&name);
    // Written beside the target and renamed, so a failed run leaves an
    // already published archive as it was.
    let partial = args.out.join(format!("{name}.partial"));
    let written = (|| {
        let source = std::fs::File::open(&args.pack)?;
        let target = std::fs::File::create(&partial)
            .with_context(|| format!("create {}", partial.display()))?;
        // One thread and no options that vary: the same pack and level
        // always give the same bytes.
        zstd::stream::copy_encode(source, &target, args.level).context("compress pack")?;
        target.sync_all().context("write compressed pack")?;
        std::fs::rename(&partial, &compressed)
            .with_context(|| format!("write {}", compressed.display()))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written?;
    let (sha256, bytes) = sha256_file(&compressed)?;
    let (unpacked_sha256, unpacked_bytes) = sha256_file(&args.pack)?;
    let url = match &args.base_url {
        Some(base) => format!("{}/{name}", base.trim_end_matches('/')),
        None => name.clone(),
    };
    let entry = RegistryPack {
        meta,
        counts,
        file: PackFile {
            url,
            bytes,
            sha256,
            compression: "zstd".to_owned(),
            unpacked_bytes,
            unpacked_sha256,
        },
    };
    let entry_path = args.out.join(format!("{}{ENTRY_SUFFIX}", entry.meta.id));
    std::fs::write(&entry_path, serde_json::to_vec_pretty(&entry)?)
        .with_context(|| format!("write {}", entry_path.display()))?;
    Ok(entry_path)
}

pub fn index(args: &IndexArgs) -> anyhow::Result<PathBuf> {
    let mut packs = Vec::new();
    let mut names: Vec<PathBuf> = std::fs::read_dir(&args.dir)
        .with_context(|| format!("read {}", args.dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(ENTRY_SUFFIX))
        })
        .collect();
    names.sort();
    for path in names {
        let entry: RegistryPack = serde_json::from_slice(&std::fs::read(&path)?)
            .with_context(|| format!("read {}", path.display()))?;
        packs.push(entry);
    }
    ensure!(
        !packs.is_empty(),
        "no *{ENTRY_SUFFIX} files in {}",
        args.dir.display()
    );
    let index = RegistryIndex {
        spec_version: pack::SPEC_VERSION,
        generated_at: args.generated_at.clone(),
        packs,
    };
    let text = serde_json::to_string_pretty(&index)?;
    // What a client would refuse must not be published.
    RegistryIndex::parse(&text)?;
    let out = args
        .out
        .clone()
        .unwrap_or_else(|| args.dir.join("index.json"));
    std::fs::write(&out, text).with_context(|| format!("write {}", out.display()))?;
    Ok(out)
}

pub fn describe(path: &Path) -> anyhow::Result<String> {
    let meta = pack::read_meta(path)?;
    let counts = pack::read_counts(path)?;
    let (sha256, bytes) = sha256_file(path)?;
    Ok(format!(
        "{}\n  id {} · version {} · snapshot {}\n  category {} · licence {} · by {}\n  \
         {} documents · {} tables · {} entities\n  {bytes} bytes · sha256 {sha256}",
        path.display(),
        meta.id,
        meta.version,
        meta.snapshot,
        meta.category,
        meta.license,
        meta.attribution,
        counts.documents,
        counts.tables,
        counts.entities,
    ))
}
