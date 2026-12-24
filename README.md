# Jellium Desktop

An unofficial [Jellyfin](https://jellyfin.org) desktop client built on [CEF](https://github.com/chromiumembedded/cef) and [mpv](https://mpv.io/).

## Downloads
### Linux
- AppImage
  - [x86_64](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/linux-appimage-x86_64.zip)
  - [aarch64](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/linux-appimage-aarch64.zip)
- Arch Linux (AUR): [jellium-desktop-git](https://aur.archlinux.org/packages/jellium-desktop-git)
- [Flatpak (non-Flathub bundle)](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/linux-flatpak-x86_64.zip)

### macOS
- [Apple Silicon](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/macos-arm64.zip)
- [Intel](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/macos-x86_64.zip)

After installing, remove quarantine: 
```
sudo xattr -cr /Applications/Jellium\ Desktop.app
```

### Windows
- [x64](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/windows-x64.zip)
- [arm64](https://nightly.link/JimmyTheJ/jellyfin-desktop/workflows/build-desktop/main/windows-arm64.zip)


## Build versions

Packages are named `jellium-desktop-0.x.y-debug` or `jellium-desktop-0.x.y-release`,
followed by the package extension. Platform and architecture are kept in the
output directory, for example `dist/windows-x64/jellium-desktop-0.1.1-release.zip`.

A new local build reserves the next patch number in `.cache/`. GitHub Actions
uses its own build sequence, with one number shared by every platform in the
`build-desktop` run. Retrying a CI run keeps its number. Change the minor
version in `src/Cargo.toml` only for a major change.

`cargo xtask build` and `cargo xtask package` build release binaries by default.
Pass `--debug` to use Cargo's debug profile. Packaging an already staged
build with `--skip-build` keeps the version and profile of that binary.

## Development

This project uses [just](https://github.com/casey/just) as a command runner.

```
Available recipes:
    [package]
    appimage ...    # [linux] build AppImage
    flatpak ...     # [linux] build Flatpak bundle
    dmg             # [macos] build Apple Disk Image (.dmg)

    [maintenance]
    outdated      # List outdated dependencies
    clean         # Remove build artifacts

    [test]
    test          # Run tests

    [lint]
    fmt           # Format workspace
    fmt-check     # Check formatting
    clippy        # Run clippy
    lint          # Lint workspace
    strict-lint   # Strict lint workspace

    [build]
    build         # Build the app

    [run]
    run *args     # Run the app
    run-mpv *args # Run the mpv CLI
```
