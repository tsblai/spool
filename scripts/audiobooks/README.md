# Spool audiobook server

Spool uploads TXT and EPUB books to this private companion service. It uses
[tts-audiobook-tool](https://github.com/zeropointnine/tts-audiobook-tool/tree/0183fa9a185805201f7111e660004f9eeeb8dfeb)
for narration and [Reader](https://github.com/danielcorsano/reader/tree/44fe27d32356ca75d74453e48ae15d9e3aac6190)
for EPUB cleanup. The upstream live playback server has no finished file endpoint.
Run this service in the TTS environment. It uses the voice, model, language and
segmentation of the selected project. It binds to loopback on Linux.

## Prepare the server

Start with a working tts-audiobook-tool installation and test a short passage
in your project. Use the linked upstream revision for compatibility with the
Python generation interface. Activate that model's virtual environment.
Install FFmpeg on the server. The upstream requirements include EbookLib and
Beautiful Soup. With the Spool checkout in the current directory, run

```sh
export SPOOL_BOOKS="$PWD/scripts/audiobooks"
git clone https://github.com/danielcorsano/reader.git ../spool-reader
git -C ../spool-reader checkout --detach 44fe27d32356ca75d74453e48ae15d9e3aac6190
sh "$SPOOL_BOOKS/prepare-reader.sh" ../spool-reader
(cd "$SPOOL_BOOKS" && python -m unittest)
```

The script copies the three pinned Reader parser, interface and classifier
modules and the MIT license into an ignored directory alongside the server.
Generate a private token once with `openssl rand -hex 32` and save it in a
password manager. Run the following from the tts-audiobook-tool checkout in
Bash, substituting the project directory. Leave the process running.

```sh
read -rsp "Server token: " SPOOL_BOOK_TOKEN
export SPOOL_BOOK_TOKEN
PYTHONPATH="$PWD" python "$SPOOL_BOOKS/server.py" --server --port 5002 --project /path/to/project
```

For a remote host, keep an SSH tunnel running on the Ubuntu desktop.

```sh
ssh -N -L 127.0.0.1:5002:127.0.0.1:5002 hostserver
```

## Connect and import

In **Settings → Server services**, enter `http://127.0.0.1:5002` and the token.
Click **Test & save audiobook server**. A private HTTPS reverse proxy also
works if it forwards the authorization header and permits book uploads and
long downloads. Spool stores the token in the user's private configuration
file under `spool/audiobooks.json` in the XDG configuration directory.

Select UTF-8 TXT or unencrypted EPUB files in **Imports**, or drag them into
Spool. Folder drops include **all** matching files, including text sidecars.
The complete source goes to your configured server. Each input can be up to
64 MiB, with a 256 MiB expanded EPUB limit. Reader estimates the boundaries
of the story and skips marked non-narrative sections. Verify the beginning
and ending of the result, since unusual books may be misclassified.

The server processes one book at a time and keeps unfinished inputs and
completed M4Bs under `~/.local/share/spool-books`. Keep this directory private.
A server restart restarts unfinished narration from the beginning. A Spool
restart resumes polling accepted jobs. Reimport the original after an
interrupted upload or a failed conversion. Identical source files share a job,
so use one server queue per library. After successful import, Spool requests
removal of the server files. The original file on your computer is unchanged.
The resulting M4B is a single narration with section pauses. No Yoto sync is
triggered automatically.
