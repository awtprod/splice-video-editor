# Packaging (Phase 7)

How native Splice becomes the Windows installer and the Linux packages. CI does all of it:
[`.github/workflows/native-release.yml`](../../.github/workflows/native-release.yml) runs on
version tags (`v0.2.0-alpha.1`, which must match `native/Cargo.toml`), manual runs and pull
requests that touch this folder. A tag also makes a GitHub release: a pre-release version (one with
a `-`) is published as a **pre-release** with its notes from `release-notes/`; any other version
stays a **draft**, published by a person. A release that exists already is never changed. Windows
version resources take the numeric part (`0.2.0`); the .deb's version is `0.2.0~alpha.1`, so it
sorts before `0.2.0`.

## Making a release

1. Merge the version's notes (`release-notes/<version>.md`) and the `native/Cargo.toml` version to
   `dev`.
2. Wait until the Native workflow (`native.yml`) is green on that `dev` commit. A push to `dev`
   cancels the run of the push before it, so a commit that was followed quickly may have no
   finished run, and a commit that changes nothing under `native/` has none at all.
3. Last of all, right before the tag, run the Native release workflow by hand (Actions > Native
   release > Run workflow, `dev`, while `dev` still points at that commit), and push the tag as soon
   as it is green. It builds and tries the packages and makes no release. It also looks for security
   notices about the libraries (cargo-deny). Native does that too, but its result may be hours old,
   and a notice can come out on any day. A version tag is never moved, so a tag whose run fails
   there costs the version number, as 0.2.0-alpha.4 did.
4. Push the tag `v<version>` on that commit. The release job refuses, before it makes anything,
   unless `native.yml` has a finished, successful run for exactly that commit (it does not wait:
   a tag pushed while `dev`'s run is still going is refused, which costs nothing but a re-run).
   If it refuses, run Native by hand for the commit (Actions > Native > Run workflow, with the tag
   as the branch or tag), and when that run is green, re-run the release job.
5. A pre-release version is published at once; any other version stays a draft for a person.

## What ships

| Package | Installs to | For |
|---|---|---|
| `Splice-<v>-windows-x64-setup.exe` | `%LOCALAPPDATA%\Programs\Splice` (per user, default) or `C:\Program Files\Splice` (all users) | Windows 10 1809+ x64 |
| `splice-video-editor_<v>_amd64.deb` | `/usr/lib/splice-video-editor`, links in `/usr/bin` | Debian 12+, Ubuntu 24.04+ |
| `splice-video-editor-<v>-linux-x64.tar.xz` | anywhere (run `./splice-app`; `./desktop-integration.sh install` adds the menu entry and file type for the user) | x64 Linux with glibc 2.36+ |
| `splice-<v>-ffmpeg-source-{linux,windows}.tar.gz` | — | the FFmpeg libraries' complete source and recipe (also inside every package) |
| `SHA256SUMS` (+ `.asc` when the release key is configured) | — | checksums |

Every package has the same tree:

```text
splice-app  splice  splice-audio  splice-aaf  splice-interchange  splice-nleprojects  splice-player  splice-braw
lib/lib{avcodec,avformat,avutil,swresample,swscale}-splice.so.N    Linux ($ORIGIN/lib rpath)
{avcodec,avformat,avutil,swresample,swscale}-N.dll                 Windows, next to the programs
README.txt
licenses/
  README.txt  SPLICE-LICENSE.txt (Apache-2.0)  THIRD-PARTY-RUST.txt
  ffmpeg/  COPYING.LGPLv2.1 LICENSE.md CREDITS BUILD-INFO.txt THIRD-PARTY-NOTICES.md
           REPLACING-FFMPEG.txt notices/ source/
  fonts/   egui's (Ubuntu Font Licence, OFL, Hack, emoji) and the title fonts' (DM Sans, IBM Plex Mono)
  embedded/py-premiere-LICENSE.txt   the Premiere exporter's effect and title templates (MIT),
           compiled in with include_bytes!/include_str!, which cargo-about cannot see
  embedded/whisper.cpp-LICENSE.txt   the C++ inside the whisper-rs-sys crate (MIT): speech to text
```

The editor finds `licenses/` beside itself (Help → Licences; `SPLICE_LICENSES_DIR` overrides).

## Where Splice keeps the user's files

| | Windows | Linux |
|---|---|---|
| Settings, panel layout, shortcuts (`preferences.json`, `layout.ron`, `keymap.txt`) | `%APPDATA%\Splice` | `$XDG_CONFIG_HOME/splice` (default `~/.config/splice`) |
| Crash-recovery autosaves | `%APPDATA%\Splice\autosave` | `$XDG_CONFIG_HOME/splice/autosave` |

`SPLICE_CONFIG_DIR` or `splice-app --config DIR` moves both. Help → About shows the folders in
use. Uninstalling (Windows uninstaller, `apt remove`) never touches them or the projects.

## Files here

| File | Does |
|---|---|
| `version.py` | prints the workspace version, the only version source; `--check-tag` for tags |
| `stage.py` | lays out one platform's tree from the release build, the FFmpeg SDK and the notices; runs the FFmpeg licence guard on it |
| `licenses/about.toml`, `about.hbs` | cargo-about's configuration and plain-text template for `THIRD-PARTY-RUST.txt` |
| `licenses/check_allowlist.py` | fails when `about.toml` and `deny.toml` accept different licences |
| `licenses/SPLICE-LICENSE.txt` | Splice's own licence, the Apache License 2.0 (the repository's `LICENSE`) |
| `release-notes/<version>.md` | the notes a release of that version carries (required for a pre-release, which is published at once) |
| `release-notes/unreleased.md` | what changed on `dev` since the last version. For a release, rename it to `<version>.md`, add the install and bug report sections of the last one, and start it again |
| `icons/` | the icon (from `assets/icon.svg`) as PNGs and `.ico`; `make_icons.py` regenerates them |
| `linux/build-release.sh` | the Linux build inside Debian 12 (pinned rustup, the toolchain in `rust-toolchain.toml`), then staging and packaging |
| `linux/build-packages.sh` | the .deb and tarball from a staged tree; derives `Depends` from the programs |
| `linux/smoke.sh` | installs and exercises the .deb in a clean container |
| `linux/io.github.awtprod.Splice.{desktop,xml}` | menu entry and the `application/x-splice-project` type (`*.splice`) |
| `windows/splice.iss` | the Inno Setup script |
| `windows/smoke.ps1` | installs and exercises the installer on the runner |

## Choices

- **Where the installer writes.** Splice installs only into a new or empty folder, or over the
  Splice already installed there: a folder that already has files is refused (a message on the
  folder page; exit code 7 for a silent `/DIR=`). Nothing is deleted by name or wildcard. An
  upgrade runs the installed version's own uninstaller first, which removes exactly what that
  version installed, then installs the new files; settings, recovery files and projects are
  never in the installation folder. CI checks a refused folder stays byte-for-byte unchanged.
- **Upgrading while Splice runs.** Windows: Setup's close-applications check (Restart Manager)
  comes after `PrepareToInstall`, so the installed version is removed later, in
  `CurStepChanged(ssInstall)`, and only when none of its programs or DLLs is in use. Setup asks to
  close Splice (silent installs close it, unless `/NOCLOSEAPPLICATIONS`), then asks again to
  close and retry; cancelling at either point, or a silent install that may not close it, stops
  before anything changes. Linux: dpkg writes each new file beside the old one and renames it
  over it, so a running Splice carries on with the files it has open and the next launch is the
  new version. Both smoke tests upgrade with Splice running.
- **Portable menu entry.** `desktop-integration.sh` quotes the folder in `Exec` as the Desktop
  Entry Specification says (`\ " ` $` escaped inside double quotes, `%` doubled, then the
  value's backslashes doubled), reads the written entry back and runs the launcher it names.
  CI runs it from a folder named `portable & test $HOME "q" 100%` and launches the editor
  through an independent parser of the entry.
- **Signing secrets reach one step each.** Windows: on tags and manual runs only (never pull
  requests), after the build and staging; the PFX goes into the user's certificate store (not
  exportable) and is deleted at once, signtool signs by thumbprint (no password on a command
  line), and the certificate and key are removed before any packaged program runs. GPG: only
  the step that signs `SHA256SUMS`, with a throw-away keyring.
- **A release is never changed.** If a release for the tag exists, draft or published, the job
  fails before anything is uploaded. After a failed run that left a draft, delete the draft (then
  re-run the job) or tag a new version.
- **Only tested commits are released.** The release job has the `actions: read` permission
  (that job only) to look up `native.yml`'s runs for the tagged commit, and refuses unless one
  finished successfully ("Making a release").
- **Pinned build inputs.** Linux: the build image by digest, its apt packages from the dated
  Debian snapshot in `native/ffmpeg/debian.sources` (the list goes into
  `build-tools-linux.txt`), rustup-init by SHA-256 and the toolchain from
  `rust-toolchain.toml`. Windows FFmpeg SDK: setup-msys2's installer (pinned by SHA-256 in the
  action) and exact MSYS2 package files from `native/ffmpeg/msys2-packages.lock`, each checked
  by SHA-256. Directly downloaded tools (Inno Setup, cargo-about, cargo-deny) by version and
  SHA-256, Actions by commit. Not pinnable: the hosted Windows runner's MSVC, LLVM and Windows
  SDK, so `build-tools-windows.txt` records their versions with each build. The smoke-test
  images are pinned by digest; their test tools come from the distributions' current archives.

- **Inno Setup 6.7.4** (pinned by SHA-256, downloaded in CI). One installer does per-user
  (no administrator) and all-users installs (`PrivilegesRequiredOverridesAllowed`), upgrades
  are keyed on a fixed `AppId`, it signs the uninstaller as well as the installer, and it is free
  for any use. WiX v6+ ships under a maintenance-fee EULA for commercial users and makes the
  dual-scope MSI awkward; NSIS needs the MultiUser plugin and more script for the same result.
- **Static MSVC runtime** (`-C target-feature=+crt-static`): nothing to install alongside Splice.
  CI fails if any program imports `vcruntime*`, `msvcp*` or the UCRT DLLs. The FFmpeg DLLs use
  the Windows 10 UCRT, which is part of the system.
- **Built on Debian 12**: the FFmpeg SDK is built there too, so the packages need glibc 2.36 at
  most. Building on the Ubuntu runner would require its much newer glibc.
- **`Depends` from the binaries**: every `DT_NEEDED` library must be one of the bundled FFmpeg
  libraries or be listed in `build-packages.sh` (an unknown one fails the build). The libc
  version is the newest symbol version used. The Vulkan loader, xkbcommon, X11 and Wayland libraries
  are opened at run time (winit, wgpu), so they are listed by hand.
- **FFmpeg replaceable**: the DLLs sit beside the programs and the Linux libraries in `lib/`;
  `licenses/ffmpeg/REPLACING-FFMPEG.txt` says how, and the full source is in every package.

## Decisions left to the owner

- **Version tags are protected** (done by the owner): the repository's tag ruleset "Protect
  release tags" restricts updates and deletions of `refs/tags/v*`, so a release tag is created
  once and never moved or deleted; a mistake is fixed by tagging the next version.
  `publish-release.sh` still checks the tag before and after publishing (a release whose tag
  cannot be confirmed afterwards is turned back into a draft). A tag may name a commit behind
  dev's tip: the script requires only that the commit is on dev.
- **Windows code signing.** Add the repository secrets `WINDOWS_SIGNING_CERT_BASE64` (the PFX,
  base64) and `WINDOWS_SIGNING_CERT_PASSWORD`. The programs, the installer and the uninstaller are
  then signed with a timestamp; without them the step is skipped with a notice. A cloud signing
  service (Azure Trusted Signing and the like) would replace the `signtool` command in the
  workflow and the `/Ssplicesign=` sign tool.
- **Release checksums signature** (optional): `SPLICE_RELEASE_GPG_KEY` (armoured private key) and
  `SPLICE_RELEASE_GPG_PASSPHRASE`.
- **The .deb `Maintainer`** is `Splice maintainers <3433736+awtprod@users.noreply.github.com>`.

## Building locally

Linux, with Docker, from the repository root (the SDK from the `native/ffmpeg` action or its
README, the notices from cargo-about):

```sh
cargo about generate --locked --fail -c native/packaging/licenses/about.toml \
    native/packaging/licenses/about.hbs -o /tmp/notices/THIRD-PARTY-RUST.txt   # in native/
docker run --rm -v "$PWD:/src" -v "$SDK:/sdk:ro" -v /tmp/notices:/notices:ro -v /tmp/out:/out \
    -e CARGO_TARGET_DIR=/target debian:bookworm-slim \
    bash /src/native/packaging/linux/build-release.sh /sdk /notices/THIRD-PARTY-RUST.txt /out
```

Windows: see the `windows` job in the workflow (release build with `crt-static`, `stage.py
--platform windows`, then `iscc /DAppVersion=… /DStage=… /DOutDir=… native\packaging\windows\splice.iss`).
