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

Data lives under `$XDG_DATA_HOME/spool` (normally ~/.local/share/spool).
YOTO_PROFILE overrides this location. Keep the corresponding keyring entries
when backing up or moving an encrypted library.

## Update

Fork maintainers with push access can run `./scripts/linux-update.sh` from
a clean linux branch. It fast-forwards from origin/linux, merges upstream/master,
rebuilds, tests, installs locally and pushes both branches together without
force. If a merge conflicts, resolve it and commit or run `git merge --abort`.
After resolving conflicts or a build failure, rerun the command.

Other users can run `git pull --ff-only && ./scripts/linux-install.sh`.
