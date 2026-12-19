//! Keep the local image compatible with data_pipeline's SquashfsImage.
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    process::{Command, Stdio},
};

pub fn pack(tree: &Path, dest: &Path) -> Result<()> {
    let parent = tree.parent().context("missing staging directory")?;
    let stage = tempfile::tempdir_in(parent)?;
    let image = stage.path().join("search.sqfs");
    let status = Command::new("mksquashfs")
        .env_remove("SOURCE_DATE_EPOCH")
        .arg(tree)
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
