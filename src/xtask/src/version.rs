use crate::paths;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

/// The Cargo workspace version establishes the current minor series.
fn components(value: &str) -> Result<[u32; 3]> {
    let parts: Vec<_> = value
        .split('.')
        .map(str::parse::<u32>)
        .collect::<Result<_, _>>()?;
    let [major, minor, patch] = parts.as_slice() else {
        bail!("Expected a version in the form 0.x.y, got {value}");
    };
    ensure!(
        *major == 0 && value == format!("{major}.{minor}.{patch}"),
        "Invalid version {value}"
    );
    Ok([*major, *minor, *patch])
}

fn base() -> Result<[u32; 3]> {
    components(
        env!("CARGO_PKG_VERSION")
            .split('-')
            .next()
            .unwrap_or_default(),
    )
}

fn patch_version([major, minor, _]: [u32; 3], patch: u32) -> String {
    format!("{major}.{minor}.{patch}")
}

pub fn resolve(reserve: bool) -> Result<String> {
    if let Some(value) = std::env::var_os("JELLIUM_BUILD_VERSION") {
        let value = value
            .into_string()
            .map_err(|_| anyhow!("Invalid JELLIUM_BUILD_VERSION"))?;
        components(&value)?;
        return Ok(value);
    }
    let base = base()?;
    if let Some(number) = std::env::var_os("JELLIUM_BUILD_NUMBER") {
        let number = number
            .into_string()
            .map_err(|_| anyhow!("Invalid JELLIUM_BUILD_NUMBER"))?;
        let patch = base[2]
            .checked_add(number.parse()?)
            .context("Build number overflow")?;
        return Ok(patch_version(base, patch));
    }

    next_local(&paths::repo_root().join(".cache"), base, reserve)
}

fn next_local(cache: &Path, base: [u32; 3], reserve: bool) -> Result<String> {
    fs::create_dir_all(cache)?;
    let series = format!("build-version-{}.{}", base[0], base[1]);
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.join(format!("{series}.lock")))?;
    lock.lock()?;
    let counter = cache.join(series);
    let previous = match fs::read_to_string(&counter) {
        Ok(stored) => stored.trim().parse::<u32>()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => base[2],
        Err(error) => return Err(error.into()),
    };
    let next = previous
        .max(base[2])
        .checked_add(1)
        .context("Build number overflow")?;
    if reserve {
        write_atomic(&counter, &next.to_string())?;
    }
    Ok(patch_version(base, next))
}

fn write_atomic(path: &Path, value: &str) -> Result<()> {
    let parent = path.parent().context("Missing version directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(file, "{value}")?;
    file.persist(path)?;
    Ok(())
}

pub const BUILT_VERSION_FILE: &str = "jellium-build-version";

pub fn record_build(out: &Path, version: &str, debug: bool) -> Result<()> {
    write_atomic(
        &out.join(BUILT_VERSION_FILE),
        &format!("{version}-{}", if debug { "debug" } else { "release" }),
    )
}

pub fn built(out: &Path) -> Result<(String, String)> {
    let path = out.join(BUILT_VERSION_FILE);
    let stored = fs::read_to_string(&path)
        .with_context(|| format!("Read {}. Run cargo xtask build first", path.display()))?;
    let (version, profile) = stored
        .trim()
        .rsplit_once('-')
        .context("Invalid staged build version")?;
    components(version)?;
    ensure!(
        matches!(profile, "debug" | "release"),
        "Invalid staged build profile"
    );
    Ok((version.to_owned(), profile.to_owned()))
}

pub fn cef_package_version() -> Result<String> {
    let lock = paths::repo_root().join("src").join("Cargo.lock");
    let lockfile =
        cargo_lock::Lockfile::load(&lock).with_context(|| format!("parse {}", lock.display()))?;
    lockfile
        .packages
        .iter()
        .find(|pkg| pkg.name.as_str() == "cef")
        .map(|pkg| pkg.version.to_string())
        .ok_or_else(|| anyhow!("`cef` package not found in {}", lock.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_increment_only_the_patch_and_preserve_old_series() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        assert_eq!(next_local(dir, [0, 1, 0], false)?, "0.1.1");
        assert_eq!(next_local(dir, [0, 1, 0], true)?, "0.1.1");
        assert_eq!(next_local(dir, [0, 1, 0], true)?, "0.1.2");
        assert_eq!(next_local(dir, [0, 2, 0], true)?, "0.2.1");
        assert_eq!(next_local(dir, [0, 1, 0], false)?, "0.1.3");
        Ok(())
    }

    #[test]
    fn staged_build_retains_its_number_and_actual_profile() -> Result<()> {
        let temp = tempfile::tempdir()?;
        record_build(temp.path(), "0.1.9", true)?;
        assert_eq!(built(temp.path())?, ("0.1.9".into(), "debug".into()));
        record_build(temp.path(), "0.1.10", false)?;
        assert_eq!(built(temp.path())?, ("0.1.10".into(), "release".into()));
        Ok(())
    }
}
