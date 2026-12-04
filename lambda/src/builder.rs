use std::path::Path;

use anyhow::{Context, Result};
use tracing::info;

use crate::config::Config;
use crate::deb;

const CONTROL_TEMPLATE: &str = include_str!("../metadata/DEBIAN/control");
const POSTINST: &str = include_str!("../metadata/DEBIAN/postinst");
const PRERM: &str = include_str!("../metadata/DEBIAN/prerm");

/// Build a .deb package for the given version and architecture. Returns true if a new deb was built.
pub async fn build(config: &Config, version: &str, arch: &str) -> Result<bool> {
    let pkg_version = format!("{version}-1");
    let deb_name = format!("awscli-v2_{pkg_version}_{arch}.deb");
    let pool_dir = config.pool_dir("awscli-v2");
    let deb_path = format!("{pool_dir}/{deb_name}");

    // Skip if already built
    if Path::new(&deb_path).exists() {
        info!("Already built: {deb_path}, skipping.");
        return Ok(false);
    }

    info!("Building awscli-v2 {pkg_version} ({arch})...");

    let zip_arch = Config::zip_arch(arch)?;
    let url = format!("https://awscli.amazonaws.com/awscli-exe-linux-{zip_arch}-{version}.zip");

    // Download
    info!("Downloading {url}...");
    let response = reqwest::get(&url)
        .await
        .with_context(|| format!("Failed to download {url}"))?;

    if !response.status().is_success() {
        anyhow::bail!("Download failed with status {}: {url}", response.status());
    }

    let zip_data = response
        .bytes()
        .await
        .with_context(|| format!("Failed to read response body from {url}"))?;

    // Extract zip
    info!("Extracting zip ({} bytes)...", zip_data.len());
    let dist_dir = config.dist_dir();
    let _ = std::fs::remove_dir_all(&dist_dir);

    // Extract aws/dist/* to {dist_dir}/opt/awscli-v2/
    let opt_dir = format!("{dist_dir}/opt/awscli-v2");
    let count = extract_dist(&zip_data, &opt_dir)?;
    info!("Extracted {count} files to {opt_dir}");

    // Create /opt/awscli-v2/bin/ with relative symlinks to the launchers above.
    // This directory is intended to be prepended to PATH for switching between
    // alternative aws implementations (e.g., Ubuntu's awscli, /usr/local/bin/aws).
    // /usr/bin/aws itself is not shipped in data.tar — postinst manages it.
    let bin_dir = format!("{opt_dir}/bin");
    std::fs::create_dir_all(&bin_dir)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../aws", format!("{bin_dir}/aws"))?;
        std::os::unix::fs::symlink("../aws_completer", format!("{bin_dir}/aws_completer"))?;
    }

    // Create DEBIAN directory with control files
    let debian_dir = format!("{dist_dir}/DEBIAN");
    std::fs::create_dir_all(&debian_dir)?;

    // Generate control file from template
    let control = CONTROL_TEMPLATE
        .replace("${VERSION}", &pkg_version)
        .replace("${ARCH}", arch)
        .replace("${APT_AWSCLI_V2_NAME}", &config.name)
        .replace("${APT_AWSCLI_V2_EMAIL}", &config.email);
    std::fs::write(format!("{debian_dir}/control"), &control)?;

    // Write postinst and prerm scripts
    std::fs::write(format!("{debian_dir}/postinst"), POSTINST)?;
    std::fs::write(format!("{debian_dir}/prerm"), PRERM)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for script in ["postinst", "prerm"] {
            std::fs::set_permissions(
                format!("{debian_dir}/{script}"),
                std::fs::Permissions::from_mode(0o755),
            )?;
        }
    }

    // Build deb
    info!(
        "Building deb package (zstd level={}, threads={})...",
        config.zstd_level, config.zstd_threads
    );
    std::fs::create_dir_all(&pool_dir)?;
    let build_start = std::time::Instant::now();
    deb::build_deb(
        Path::new(&dist_dir),
        Path::new(&deb_path),
        config.zstd_threads,
        config.zstd_level,
    )?;
    let build_elapsed = build_start.elapsed();
    let deb_size = std::fs::metadata(&deb_path)?.len();

    // Clean up staging
    let _ = std::fs::remove_dir_all(&dist_dir);

    info!(
        "Done: {deb_path} ({:.1} MB, {:.1}s)",
        deb_size as f64 / 1_000_000.0,
        build_elapsed.as_secs_f64()
    );
    Ok(true)
}

/// Extract the `aws/dist/*` entries of the AWS CLI zip into `opt_dir`.
/// Returns the number of entries in the archive.
pub fn extract_dist(zip_data: &[u8], opt_dir: &str) -> Result<usize> {
    let cursor = std::io::Cursor::new(zip_data);
    let mut archive = zip::ZipArchive::new(cursor).context("Failed to open zip archive")?;

    std::fs::create_dir_all(opt_dir)?;

    let prefix = "aws/dist/";
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let name = file.name()?.to_string();

        if !name.starts_with(prefix) {
            continue;
        }

        let relative = &name[prefix.len()..];
        if relative.is_empty() {
            continue;
        }

        // Reject zip entries that would escape opt_dir (Zip Slip).
        // The upstream AWS CLI zip is trusted, but a malformed/tampered archive
        // could otherwise write outside the staging area.
        let rel_path = Path::new(relative);
        if rel_path.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            anyhow::bail!("Refusing zip entry with unsafe path: {name}");
        }

        // The upstream archive has no symlinks; refuse rather than write the
        // link target out as a regular file.
        if file.is_symlink() {
            anyhow::bail!("Refusing symlink zip entry: {name}");
        }

        let target = format!("{opt_dir}/{relative}");

        if file.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = Path::new(&target).parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut outfile = std::fs::File::create(&target)?;
            std::io::copy(&mut file, &mut outfile)?;

            // Preserve executable permissions, dropping setuid/setgid/sticky bits.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Some(mode) = file.unix_mode() {
                    std::fs::set_permissions(
                        &target,
                        std::fs::Permissions::from_mode(mode & 0o777),
                    )?;
                }
            }
        }
    }

    Ok(archive.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_zip(build: impl FnOnce(&mut zip::ZipWriter<std::io::Cursor<Vec<u8>>>)) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        build(&mut w);
        w.finish().unwrap().into_inner()
    }

    fn opts(mode: u32) -> SimpleFileOptions {
        SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(mode)
    }

    #[test]
    fn extracts_dist_entries_and_masks_special_bits() {
        let data = make_zip(|w| {
            w.add_directory("aws/dist/lib/", opts(0o755)).unwrap();
            w.start_file("aws/dist/aws", opts(0o4755)).unwrap();
            w.write_all(b"#!bin").unwrap();
            w.start_file("aws/dist/lib/data.txt", opts(0o644)).unwrap();
            w.write_all(b"data").unwrap();
            w.start_file("aws/install", opts(0o755)).unwrap();
            w.write_all(b"skip").unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let opt = dir.path().join("opt");
        let opt = opt.to_str().unwrap();

        assert_eq!(extract_dist(&data, opt).unwrap(), 4);

        assert_eq!(std::fs::read(format!("{opt}/aws")).unwrap(), b"#!bin");
        assert_eq!(
            std::fs::read(format!("{opt}/lib/data.txt")).unwrap(),
            b"data"
        );
        assert!(!Path::new(&format!("{opt}/install")).exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &str| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode(&format!("{opt}/aws")), 0o755);
            assert_eq!(mode(&format!("{opt}/lib/data.txt")), 0o644);
        }
    }

    #[test]
    fn rejects_symlink_entries() {
        let data = make_zip(|w| {
            w.add_symlink("aws/dist/link", "/etc/passwd", opts(0o777))
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let err = extract_dist(&data, dir.path().to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
    }

    #[test]
    fn rejects_path_traversal() {
        let data = make_zip(|w| {
            w.start_file("aws/dist/../evil", opts(0o644)).unwrap();
            w.write_all(b"x").unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let err = extract_dist(&data, dir.path().to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("unsafe path"), "{err}");
    }

    /// Extract a real AWS CLI zip:
    /// `AWSCLI_ZIP=/path/to/awscli.zip cargo test extracts_real -- --ignored`
    /// Set `AWSCLI_ZIP_OUT=/dir` to keep the extracted tree for inspection.
    #[test]
    #[ignore]
    fn extracts_real_awscli_zip() {
        let path = std::env::var("AWSCLI_ZIP").expect("set AWSCLI_ZIP");
        let data = std::fs::read(path).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let opt = std::env::var("AWSCLI_ZIP_OUT")
            .unwrap_or_else(|_| dir.path().to_str().unwrap().to_string());
        let opt = opt.as_str();
        extract_dist(&data, opt).unwrap();
        assert!(Path::new(&format!("{opt}/aws")).is_file());
        assert!(Path::new(&format!("{opt}/aws_completer")).is_file());
    }
}
