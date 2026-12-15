# Spool on Linux

Use the `linux` branch. The fork keeps `master` aligned with damione1/spool.
Linux builds display **nightly**. Update them from source.

## Install on Ubuntu

Use a desktop session with a working Vulkan driver, audio, a file chooser portal
and an unlocked Secret Service provider such as GNOME Keyring. Install rustup
and the build dependencies. Cargo uses the version in rust-toolchain.toml.

```sh
sudo apt install build-essential cmake clang pkg-config perl python3 git ffmpeg libasound2-dev libfontconfig1-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb-xkb-dev
git clone -b linux https://github.com/tsblai/spool.git
cd spool
git remote add upstream https://github.com/damione1/spool.git
cp .env.example .env
```

Set YOTO_CLIENT_ID in the ignored .env file to your public Yoto developer
client ID. Register the callback `http://127.0.0.1:8787/callback`.
The ID is compiled into the binary. Keep client secrets out of this file.

Run `./scripts/linux-install.sh`. It builds the desktop app, exercises audio
import and trimming with a temporary library, then installs the Spool menu
entry and `~/.local/bin/spool`. Close and reopen Spool after reinstalling.
The system provides /usr/bin/ffmpeg and /usr/bin/ffprobe. Leave YOTO_DEV_TOOLS
unset for this setup. A tools directory beside the binary requires the upstream
manifest and integrity checks.

## Library storage

Spool keeps the catalog, podcasts and other imported audio in one library under
`~/Audio/Spool`. The first launch moves the previous XDG profile on the same
filesystem and leaves a compatibility link. Close all Spool clients first.
`YOTO_PROFILE` still overrides the location. Existing standalone downloads
are left untouched.

In **Account and sync**, use **Encrypt library** to change storage for the
whole library. Encryption starts on. Close all clients and reopen to apply
the choice. Allow enough disk space for a temporary copy. With encryption off,
anyone with file access can read the SQLite catalog and media. Internal asset
names stay stable. Backups remain encrypted and the desktop keyring still
holds credentials and the library key.

## Update

Fork maintainers with push access can run `./scripts/linux-update.sh` from
a clean linux branch. It fast-forwards from origin/linux, merges upstream/master,
rebuilds, tests, installs locally and pushes both branches together without
force. If a merge conflicts, resolve it and commit or run `git merge --abort`.
After resolving conflicts or a build failure, rerun the command.

Other users can run `git pull --ff-only && ./scripts/linux-install.sh`.

## Import a podcast

Open **Import audio**, paste the public HTTPS RSS feed under **Import a podcast**
and select **Newest first** or **Oldest first**. Either button starts downloading
the whole available feed, including linked next pages. Check available disk
space for large shows. Keep Spool open. Stop leaves completed audio in your
library. Importing the same URL again reuses episodes by GUID (or enclosure
URL when there is no GUID) and creates fresh local playlists.

Review the ordered episode titles below the importer. Spool starts another
numbered playlist before crossing 100 tracks or five hours. One episode over
five hours needs manual splitting. Publishing is separate. Sign in and choose
**Send playlist to Yoto** for each playlist you want to upload.

This is a one-time import of the publisher's RSS archive. Some publishers
expose only recent episodes. Dates determine playback order. Undated items
follow dated ones in feed order for newest first and reverse order for oldest
first. Use direct HTTPS audio enclosures (MP3, AAC, M4A, Ogg, FLAC or WAV).
Each download is limited to 512 MiB, each RSS page to 32 MiB, and each feed
to 100 pages. Missing or failed episodes are counted at the end.
