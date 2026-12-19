//! Keep the local image compatible with data_pipeline's SquashfsImage.
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    process::{Command, Stdio},
};

pub fn pack(tree: &Path, dest: &Path) -> Result<()> {
    squash(&[tree], dest)
}

/// Combine existing immutable inputs directly. No copies of the planet index
/// or loose files in object storage. The release uploader uses the original
/// geocoder.json alongside the resulting image.
pub fn bundle(packs: &Path, geocoder: &Path, dest: &Path) -> Result<()> {
    let index = geocoder.join("index");
    let categories = geocoder.join("categories");
    let tagger = geocoder.join("tagger.model");
    let manifest = packs.join("manifest.json");
    let grid = packs.join("8");
    ensure!(
        airmail::index::schema_version(&index)? == airmail::index::SCHEMA_VERSION,
        "wrong global index schema"
    );
    ensure!(
        index.join("meta.json").is_file() && categories.is_dir() && tagger.is_file(),
        "incomplete global index or models"
    );
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest)?)?;
    ensure!(
        data["format"] == crate::catalog::VERSION && data["zoom"] == 8,
        "wrong pack format"
    );
    let release = data["release"].as_str().context("missing map release")?;
    let cells = data["cells"].as_object().context("missing cells")?;
    ensure!(!cells.is_empty(), "no search cells");
    for (key, entry) in cells {
        let cell = key
            .strip_prefix("8/")
            .context("invalid zoom")?
            .parse::<crate::Cell>()?;
        ensure!(
            key == &format!("8/{}/{}", cell.0, cell.1),
            "noncanonical cell"
        );
        let path = packs.join(format!("{key}.ogp"));
        let reader = og::pack::Reader::open(&path)?;
        let region: serde_json::Value = serde_json::from_slice(
            &reader
                .container()
                .section(crate::catalog::REGION, crate::catalog::VERSION)?,
        )?;
        ensure!(
            region["release"] == release
                && region["z"] == 8
                && region["x"] == cell.0
                && region["y"] == cell.1,
            "wrong pack at {key}"
        );
        for (member, file) in [
            ("places", og::pack::places::sidecar_path(&path)),
            ("pack", path),
        ] {
            ensure!(
                entry[member] == serde_json::to_value(crate::Asset::read(&file)?)?,
                "{key} {member} checksum mismatch"
            );
        }
    }
    squash(&[&index, &categories, &tagger, &manifest, &grid], dest)
}

fn squash(inputs: &[&Path], dest: &Path) -> Result<()> {
    ensure!(!dest.try_exists()?, "output already exists");
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let image = stage.path().join("search.sqfs");
    let status = Command::new("mksquashfs")
        .env_remove("SOURCE_DATE_EPOCH")
        .args(inputs)
        .arg(&image)
        .args([
            "-noappend",
            "-quiet",
            "-no-progress",
            "-comp",
            "zstd",
            "-Xcompression-level",
            "3",
            "-b",
            "131072",
            "-no-xattrs",
            "-all-root",
            "-mkfs-time",
            "0",
            "-all-time",
            "0",
        ])
        .status()
        .context("launch mksquashfs")?;
    ensure!(status.success(), "mksquashfs exited with {status}");
    for flag in ["-s", "-l"] {
        let status = Command::new("unsquashfs")
            .arg(flag)
            .arg(&image)
            .stdout(Stdio::null())
            .status()
            .context("launch unsquashfs")?;
        ensure!(status.success(), "unsquashfs {flag} exited with {status}");
    }
    // Same filesystem, atomic publication without replacing another build.
    std::fs::hard_link(&image, dest)?;
    Ok(())
}
