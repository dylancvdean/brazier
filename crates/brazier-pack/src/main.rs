//! `brazier-pack`: builds knowledge packs from upstream data already on disk
//! and prepares them for a registry.
//!
//! The tool never fetches anything. A worker downloads the upstream files,
//! runs `build`, then `publish` and `index`, and uploads the output directory.
//! Identical inputs and arguments give byte-identical output.

mod adapters;
mod publish;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use anyhow::Context;
use brazier_knowledge::pack::{self, PackMeta, PackWriter};
use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "brazier-pack", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build a pack from upstream files.
    Build {
        #[command(subcommand)]
        source: Box<Source>,
    },
    /// Compress a pack and write its registry entry next to it.
    Publish(publish::PublishArgs),
    /// Combine the registry entries in a directory into one index.
    Index(publish::IndexArgs),
    /// Print a pack's provenance and what it holds.
    Inspect { pack: PathBuf },
}

#[derive(Subcommand)]
enum Source {
    /// GeoNames: a directory with `countryInfo.txt` and a `cities*.txt` or `allCountries.txt` dump.
    Geonames(BuildArgs),
    /// RFCs: a directory with `rfc-index.xml` and, optionally, `rfcNNNN.txt` files.
    Rfc(BuildArgs),
    /// Wikidata: a JSON dump (one entity per line), or `-` to read it from standard input.
    Wikidata {
        #[command(flatten)]
        build: BuildArgs,
        /// Keep only these properties, for example `P31,P17,P1082`. Without it every statement is kept.
        #[arg(long, value_delimiter = ',')]
        properties: Vec<String>,
        /// Keep only entities that are an instance of (P31) one of these, for example `Q6256,Q515`.
        #[arg(long, value_delimiter = ',')]
        instance_of: Vec<String>,
    },
    /// Tables from CSV or TSV files, described by a JSON manifest.
    Tables(BuildArgs),
    /// Documents from a JSON Lines file with `id`, `title`, `url` and `body` fields.
    Documents(BuildArgs),
}

/// Where to read and write, and the provenance to record in the pack.
#[derive(Args)]
pub struct BuildArgs {
    /// Upstream file or directory.
    #[arg(long)]
    pub input: PathBuf,
    /// Directory to write `<id>.bkp` into.
    #[arg(long)]
    pub out: PathBuf,
    /// Version of this build, for example `2026.10`.
    #[arg(long)]
    pub version: String,
    /// Date of the upstream data, `YYYY-MM-DD` or `YYYY-MM`.
    #[arg(long)]
    pub snapshot: String,
    #[arg(long)]
    pub id: Option<String>,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub summary: Option<String>,
    #[arg(long)]
    pub category: Option<String>,
    /// Shared id of a collection split into several packs.
    #[arg(long)]
    pub group: Option<String>,
    /// What the collection is split by: `discipline`, `jurisdiction` or `court`.
    #[arg(long)]
    pub partition_kind: Option<String>,
    /// This pack's value of that split, for example `California`.
    #[arg(long)]
    pub partition: Option<String>,
    #[arg(long)]
    pub language: Option<String>,
    #[arg(long)]
    pub license: Option<String>,
    #[arg(long)]
    pub license_url: Option<String>,
    #[arg(long)]
    pub attribution: Option<String>,
    #[arg(long)]
    pub homepage: Option<String>,
}

impl BuildArgs {
    /// The pack's provenance: what the command line gave, else the adapter's defaults.
    pub fn meta(&self, defaults: PackMeta) -> PackMeta {
        let pick = |given: &Option<String>, default: String| given.clone().unwrap_or(default);
        PackMeta {
            id: pick(&self.id, defaults.id),
            version: self.version.clone(),
            title: pick(&self.title, defaults.title),
            summary: pick(&self.summary, defaults.summary),
            category: pick(&self.category, defaults.category),
            group: pick(&self.group, defaults.group),
            partition_kind: pick(&self.partition_kind, defaults.partition_kind),
            partition: pick(&self.partition, defaults.partition),
            language: pick(&self.language, defaults.language),
            snapshot: self.snapshot.clone(),
            license: pick(&self.license, defaults.license),
            license_url: pick(&self.license_url, defaults.license_url),
            attribution: pick(&self.attribution, defaults.attribution),
            homepage: pick(&self.homepage, defaults.homepage),
            builder: format!("brazier-pack {}", env!("CARGO_PKG_VERSION")),
        }
    }

    pub fn writer(&self, defaults: PackMeta) -> anyhow::Result<PackWriter> {
        let meta = self.meta(defaults);
        anyhow::ensure!(
            pack::valid_id(&meta.id),
            "pass --id: `{}` is not a pack id",
            meta.id
        );
        anyhow::ensure!(!meta.title.is_empty(), "pass --title");
        std::fs::create_dir_all(&self.out)
            .with_context(|| format!("create {}", self.out.display()))?;
        let destination = self.out.join(format!("{}.{}", meta.id, pack::EXTENSION));
        PackWriter::create(&destination, &meta)
    }
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Build { source } => {
            let path = match *source {
                Source::Geonames(args) => adapters::geonames::build(&args)?,
                Source::Rfc(args) => adapters::rfc::build(&args)?,
                Source::Wikidata {
                    build,
                    properties,
                    instance_of,
                } => adapters::wikidata::build(&build, &properties, &instance_of)?,
                Source::Tables(args) => adapters::tables::build(&args)?,
                Source::Documents(args) => adapters::documents::build(&args)?,
            };
            println!("{}", publish::describe(&path)?);
        }
        Command::Publish(args) => println!("{}", publish::publish(&args)?.display()),
        Command::Index(args) => println!("{}", publish::index(&args)?.display()),
        Command::Inspect { pack } => println!("{}", publish::describe(&pack)?),
    }
    Ok(())
}
