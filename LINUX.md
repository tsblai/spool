# Spool on Linux

Use the `linux` branch. The fork keeps `master` aligned with damione1/spool.
Linux builds display **nightly**. Update them from source.

## Install on Ubuntu

Use a desktop session with a working Vulkan driver, audio, a file chooser portal
and an unlocked Secret Service provider such as GNOME Keyring. Install rustup
and the build dependencies. Cargo uses the version in rust-toolchain.toml.

```sh
sudo apt install build-essential cmake clang pkg-config perl python3 python3-mutagen git ffmpeg python3-gi python3-gst-1.0 gir1.2-gstreamer-1.0 gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-libav gstreamer1.0-pulseaudio libfontconfig1-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb-xkb-dev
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

## Background jobs and catalogue upgrades

On first launch with catalogue schema 5, Spool backs up an older catalogue
and its audio in the library’s `backups` directory before migrating. Allow
space for a copy of the library. Close older Spool processes before opening
the upgraded catalogue. Earlier versions cannot open schema 5.

Library imports run in queue order on a dedicated worker. They can finish
while Spool uploads tracks or waits for Yoto to process a playlist. Encoding
and publishing share a separate worker so two jobs cannot prepare the same
track at once.

The scheduler checks indexed due times and waits for queue changes between
retries. Completed jobs stay in the same database for recovery and publication
history. Imports shows the latest 200 jobs, with older entries on earlier
pages. Dismissing an entry preserves the publication record.

The status bar reports scheduler errors during retries. A failed final write
retries saving the result without repeating the operation. If a publication
was interrupted, check **Imports** for reconciliation before uploading again.

## Library cards

Drop files or folders anywhere in Spool. The scanner includes nested disc
folders, ignores unsupported files and symbolic links, and queues each path
only once per drop. Folder contents enter the queue in natural filename order
so track 2 precedes track 10. The active library’s managed assets are excluded.

For a local Yoto export, choose **Add an audio file** and select `card.json`,
or drop the folder. Keep the MP3, M4A, M4B or FLAC files and optional
`cover.jpg`, `cover.jpeg` or `cover.png` beside the JSON. Spool matches files
by their one-based numeric prefixes or by title for unnumbered files.
It checks for missing or ambiguous matches before importing the book.

The JSON supplies the book title, author, track titles and playback order.
Spool copies the audio without re-encoding and writes descriptive tags and
artwork to the library copies. It ignores ownership data and remote links.
Repeat the import after an interruption to skip previously imported tracks.

Spool uses the embedded track title when available and falls back to the
filename for untagged local files. Podcast episodes use their RSS titles.
On startup, Spool checks older tracks still named after their source files
in the background. It leaves custom names alone. Sync the book again to send
updated track titles to Yoto.

Spool converts embedded album artwork to a 16×16 Yoto icon during import.
It prefers the front cover, preserves the original audio and artwork, and
reuses identical icons. Older recordings are checked in the background.
Existing icons are preserved. Unsupported or oversized covers do not stop
audio imports. Podcast icons continue to come from RSS.

Albums open in **Disc & track** order. Spool reads numeric tags such as
`02/03` and `10/12`, as well as vinyl sides like `B2`. When track tags are
missing, it checks for filename prefixes like `2-10 Finale.flac` or `03 Song.mp3`.
A missing disc defaults to disc one for numbered tracks. Titles break ties.
Selecting tracks from a single album also uses this order for playlists.

Open a book in **Library**, tick one or more files and choose **Add to Book**
or **New Book** in the selection bar. The move replaces each file’s previous
membership, including automatic podcast or album grouping. New books appear
under `assets/Books/` when library encryption is off.

Spool writes the book title to the Album tag of each managed recording using
Mutagen. **Rename** also updates current members. Source
files outside Spool, artist tags, chapter marks and playlists are unchanged.
The managed recordings are staged before the catalogue switches to the new
versions. Allow space for the selection. An unsupported tag format cancels
the whole batch. Existing Yoto playlists require a separate sync.

Podcast imports group by show name. Local files group by album and album
artist when present. Shows with identical names share a card, as do albums
with the same title and no album artist. **Other audio** holds untagged files.
The first launch scans older local imports in the background. A file may
appear in **Other audio** until its tags have been read.

To refresh all existing originals in a closed library, run
`cargo run --locked -p yoto-infra --example refresh_library` from the checkout.
The tool checks each file, fills missing title and artwork information, and
organizes managed paths without starting pending imports or Yoto uploads.
It leaves manually named tracks and existing icons in place.

## Compress a book

Open a book and choose **Compress** beside **Sync to Yoto**. This appears only
for books with eligible lossless audio such as FLAC, ALAC or uncompressed PCM
in WAV or AIFF. The confirmation covers the whole book, including files hidden
by search. Compression permanently replaces those library originals with
AAC in M4A at about 128 kbps. Multichannel recordings are downmixed to stereo.
Back up your lossless files first. MP3, AAC and other lossy tracks stay unchanged.

Spool checks the converted files before switching the book over in one
transaction. Allow temporary disk space for the converted book. The operation
does not upload anything to Yoto or modify source files outside the library.

## Sync a book to Yoto

**Playlists → Download to library** links a fully downloaded audio playlist to
its local book. Both views show a checkmark for the selected account. Downloading
doesn’t upload anything. Use **Sync to Yoto** to update the original playlist
after editing the book. Run Download again to link an older download.
Mixed live streams and compilations spread across books stay unlinked.

Sign in, open **Library**, choose a book and click **Sync to Yoto**.
This queues the full book, including files hidden by search. Albums use disc and track order. Podcasts use the saved episode order. Other books keep their import order.
Spool uses each file’s latest finished cut or the original. Check **Imports**
for progress, failures or conflicts. Queued uploads still need Yoto confirmation.

Sync fills empty playlist fields from the podcast’s public show credits or the
book’s embedded tags. These include author, narrator, description, languages,
category, copyright, notes and explicit age limits when available. Each part
inherits the same details. A Library author override takes priority on sync.

Every part gets the full-resolution embedded album image or RSS show artwork
when available. If a feed has no show artwork, Spool tries episode artwork.
The player display keeps its 16×16 icons. Yoto handles final cover conversion.
Sync again to add covers to existing linked playlists. For older podcasts
without a saved feed, use **Rescan** to link the feed first.

Spool plans chapter tracks and long recordings before splitting the book into
numbered playlists. Each part fits 100 tracks, five hours and 500 MB at the
configured MP3 bitrate. Even a single long file can span multiple playlists.
Run **Sync to Yoto** again after changing the library. It skips unchanged
parts and updates the playlists linked to this book and account, including
after renaming the book. It uses imported audio, so changes to external
source files require importing them into the library again.

The first book sync creates its own playlists. Existing manually published
playlists with similar titles stay separate. If fewer parts are needed later,
surplus Yoto playlists stay available for manual review. A sync can replace
track edits in linked playlists. Keep independent edits in a separate copy.

## M4B audiobooks

Choose or drop an unprotected M4B file to add it to **Library → Books**.
Spool reads the book title, artist, album and embedded chapter marks. When
there is no album tag, the book uses its title or filename. Add the book to
a playlist to use the chapter marks as track boundaries. Spool retains the
original file and prepares MP3 tracks for Yoto. A single Yoto card still
has a five-hour and 100-track limit.

Internet Archive and AudioVault imports also accept M4B files. These use the
collection title and track names supplied by the importer.

## Library storage

Spool keeps the catalog, podcasts and other imported audio in one library under
`~/Audio/Spool`. The first launch moves the previous XDG profile on the same
filesystem and leaves a compatibility link. Close all Spool clients first.
`YOTO_PROFILE` still overrides the location. Existing standalone downloads
are left untouched.

In **Settings**, use **Encrypt library** to change storage for the
whole library. Encryption starts on. Close all clients and reopen to apply
the choice. Allow enough disk space for a temporary copy. With encryption off,
anyone with file access can read the SQLite catalog and media. Encrypted libraries keep opaque filenames.
Backups remain encrypted and the desktop keyring still
holds credentials and the library key.

### Files in an unencrypted library

Under `~/Audio/Spool/assets`, **Podcasts**, **Albums**, **Internet Archive**,
**AudioVault** and **Other audio** hold the original recordings. Album artists,
books and shows become folders when available. **Waveforms**, **Artwork** and
**Yoto** hold waveform data, images and prepared tracks separately.

The first launch moves existing files in place. Repeated titles get numbered
suffixes. Spool keeps a hidden `.spool-paths.json` index and uses the same asset
IDs for playlists, playback and backups. Rename books inside Spool. Avoid
manually moving or editing managed files, removing the index, or opening a
migrated library with an older build. Use **Export library** for a portable
backup. Enabling encryption returns files to anonymous encrypted storage.

## Update

**Updates** checks only `tsblai/spool` on `linux`. Choose **Build and install**
to fast-forward the installation checkout to the checked revision, run the
installer and tests, then reopen Spool. Keep the original checkout clean and
in place. The terminal equivalent is `./scripts/linux-update.sh`. Neither path
pushes changes or merges upstream. The installer requires a Git checkout.

Fork maintainers with push access can run `./scripts/linux-sync-upstream.sh` from
a clean linux branch. It fast-forwards from origin/linux, merges upstream/master,
rebuilds, tests, installs locally and pushes both branches together without
force. If a merge conflicts, resolve it and commit or run `git merge --abort`.
After resolving conflicts or a build failure, rerun the command.

Other users can run `git pull --ff-only && ./scripts/linux-install.sh`.

## Search and import from the web

In **Imports**, use the same box for links and search terms. Paste a URL to
show the available import actions. Spool detects the source locally. A public
HTTPS URL from an unrecognized host is treated as a possible podcast feed
and checked when you choose an episode order.

To find content, type a title and click **Search**. Choose Apple Podcasts,
YouTube, LibriVox, Internet Archive, AudioVault movies or AudioVault TV shows to open
results in your browser. Paste the selected link back into Spool. Radio
Browser opens the station search in **Radio** with your query filled in.
AudioVault uses the saved download workflow below.

## Nextcloud audiobooks

In **Settings → Server services**, attach the HTTPS share link for a Nextcloud folder and its share password. Use a read-only folder link with one directory per book. Spool lists audio inside each directory, including disc subfolders. It ignores non-audio files and loose files at the root. **Disconnect** forgets the local connection and keeps your books. To revoke access, remove the link in Nextcloud.

Open **Imports** to load the cards below the existing import tools. **Files** shows track names and formats. **Download** adds a book to the local library. Up to three tracks transfer concurrently, with numeric filename ordering and existing disc and track tags used for library sorting. Spool sets Album on the local copies only. **Refresh** discovers new folders and files. **Resume** skips files already imported from that share at the same path. Changes to a file in place are not detected.

The share URL and password are stored in a private (0600) file under the user configuration directory at `spool/nextcloud.json`. The pending import contains only a book identifier. A tailnet-only share requires Tailscale connectivity.

## Import LibriVox books

Paste a LibriVox book page or its RSS link into **Imports** and choose
**Import book**. Spool saves chapters in catalogue order with book, author,
reader and track tags and available cover art. Using the same link again
skips chapters already in the library, even if the removal setting changes.

**Remove LibriVox announcements** defaults on when MinusPod is configured.
For English books, Spool sends up to the first 45 and last 30 seconds of
each eligible chapter to the existing temporary MinusPod feed. This needs
word timestamps from the original-segments API. Spool checks for standard
English notices and pauses, then copies the remaining MP3 frames locally.
Reader credits, ordinary chapter endings and uncertain matches are retained.
Other languages and chapters under 25 seconds import unchanged. Uncheck the
option to import without MinusPod or to keep all notices.

## Import YouTube audio

Open **Imports** and paste a public video, Shorts, YouTube Music
or playlist URL. **Import video** extracts one video even if the URL includes
a playlist. **Import playlist** uses the playlist ID in the link and imports
available tracks in order as a single library book.

Install a recent `yt-dlp` on the desktop PATH or in `/usr/local/bin`.
Spool uses FFmpeg and prefers M4A audio. It adds titles, artist or channel,
album, track number, description, source link and available thumbnail artwork.
The thumbnail also supplies the Yoto display icon. For playlists, the playlist
owner is the album artist. Individual tracks retain their own artist tags.

Spool runs yt-dlp without user configuration, browser cookies or plugins.
Live streams and upcoming videos are skipped. When some tracks fail, import
the same link again to retry them. Spool skips completed videos within that
playlist. A separate single-video import is independent of the playlist.
Some YouTube formats require a JavaScript runtime supported by yt-dlp.

## Import an Internet Archive folder

In **Imports**, paste an
`https://archive.org/details/IDENTIFIER` link or a
`https://archive.org/download/IDENTIFIER/FOLDER/` link. Choose **Import folder**.
For a bare item identifier, enter it and choose **Search → Import by Archive ID**.
Spool reads the public file list, prefers playable originals over alternate
formats and includes nested folders. It accepts up to 1 GiB per online track.
Restricted items require a separate authorized download.

## Find a film or TV show

In **Imports**, type the title and choose **Search → AudioVault movies** or
**AudioVault TV shows**. Sign in and choose the matching download in your browser.
If the site redirects you after verification, repeat the search. In Spool,
choose **Import download** and select the audio files or a season ZIP.
The search term becomes the book name. For a direct AudioVault link without
a search term, Spool uses the first downloaded filename. ZIP imports accept up to 5,000 entries, 1 GiB per audio track
and 8 GiB of audio in total. Spool leaves your browser download in place.

Both sources add audio to the same library and create local playlists in
natural filename order. Reimporting the same source with the same filenames
reuses library tracks and creates fresh playlists. Stopping leaves completed
tracks in the library. Only import material you have permission to use.

## Import a podcast

Open **Imports**, paste an Apple Podcasts link or public HTTPS RSS feed
and select **Newest first** or **Oldest first**. Either button starts downloading
the whole available feed, including linked next pages. Apple episode links
also import the full show. Spool looks up the show ID in the linked storefront
and saves the publisher’s public RSS URL for duplicate detection and rescans.
Apple subscription-only episodes are unavailable. Check available disk
space for large shows. Keep Spool open. Stop leaves completed audio in your
library. Importing the same URL again reuses episodes by GUID (or enclosure
URL when there is no GUID) and creates fresh local playlists.

Spool converts episode artwork or the show's fallback image to a 16×16
Yoto icon. Images must be reachable by HTTPS and at most 8 MB. Existing
icons are preserved. To fill in missing icons for an older show, import
the same RSS URL again with the same ad removal setting.

Review the ordered episode titles below the importer. Spool starts another
numbered playlist before crossing 100 tracks or five hours. For very long episodes
or an entire show, open the library book and use **Sync to Yoto**. Alternatively,
**Send playlist to Yoto** publishes an individual local playlist separately.

### Rescan a podcast

Open the podcast in **Library → Books** and select **Rescan**. Spool checks
the complete feed for new episodes, missing entries and missing recordings.
It uses the original order and MinusPod setting. For older imports, enter
the original feed URL and choose the order once. Spool verifies the URL
against the saved episode identifiers. The URL is stored in the catalogue,
so use public feeds only. **Stop rescan** keeps completed downloads.

**Episode order** places backfilled episodes between their neighbours.
Episodes no longer listed by the publisher remain in the library. Moving an
episode to another book keeps it there. Deleting one entirely makes it
eligible for download again. Rescanning leaves existing playlists unchanged.
Use **Sync to Yoto** to send the updated book.

If a recording is missing from disk, Spool verifies the replacement against
the original checksum. A changed recording can replace a missing unedited
original. When existing edits, chapters or prepared versions depend on the
old recording, restore it from a backup instead.

Rescans run on request. Some publishers
expose only recent episodes. Dates determine playback order. Undated items
follow dated ones in feed order for newest first and reverse order for oldest
first. Use direct HTTPS audio enclosures (MP3, AAC, M4A, Ogg, FLAC or WAV).
Each download is limited to 512 MiB, each RSS page to 32 MiB, and each feed
to 100 pages. Missing or failed episodes are counted at the end.

### Strip ads with MinusPod

**Strip ads** is off by default. Turn it on before choosing either episode
order. Spool validates the instance first, then sends audio one episode at
a time to the configured server. It converts non-MP3 input with FFmpeg and
imports the processed MP3 into the same library. Episodes that fail processing
are skipped. Check the import summary and listen to cuts before publishing.
Detection may miss ads or cut speech you wanted to keep.

The original and processed versions have distinct cache identities. Importing
in both modes keeps both versions in the library. Spool requests deletion of
each temporary server episode after processing. Interrupted imports or network
failures can leave jobs on the server. Check the dedicated feed after an
interruption. Server logs and backups follow the instance's retention policy.

#### Connect an instance

In **Settings → Server services**, enter the MinusPod base URL and an API
token, then choose **Test & save**. Spool verifies the local feed named
`spool` and checks access to the settings API before saving. Keep the token
blank to reuse the stored token on the same server. A new address requires
a new token. Spool stores the connection in `~/.config/spool/minuspod.json`
(or under `$XDG_CONFIG_HOME`) with mode 600.

Use HTTPS or an SSH tunnel at `http://127.0.0.1:18271`. **Restart tunnel**
restarts the installed `spool-minuspod.service` user unit. **Refresh** reads
the saved server’s current settings. **MinusPod settings** opens its web
interface for provider, transcription and feed configuration. The local
feed needs processing enabled. No-LLM detection can use known patterns.

**AdSieve** controls apply to the entire instance. Choose whether to receive
patterns, whether to match them during processing, and daily or weekly
updates. **Apply** saves those changes. **Sync now** requests a pattern
refresh. Manage contributions directly in MinusPod.

The offline tests run during installation. To check a live instance, set
`SPOOL_TEST_AD_MP3` to a disposable synthetic MP3 with a clear sponsor break
and run `cargo test -p yoto-desktop podcast::minuspod::tests::live_cut -- --ignored --nocapture`.

## Editing the local library

Right-click a book or its open title and choose **Rename**, or double-click
the name in either view. Choose **Change author** from the same menu to
edit the displayed author. Clear the field
to restore the imported author. The override changes display and search, and is
sent on the next book sync. Clearing it leaves existing Yoto credits intact.
The source artist and podcast identity stay unchanged.

Right-click a file inside a book and choose **Rename file**.
Enter a title without the extension. Spool manages its own filenames and
leaves the original source file alone.

## Local playback

Linux previews use GStreamer playbin through a persistent, isolated Python
worker. Spool verifies the source and decrypts it when needed, then GStreamer
decodes only as playback progresses. The same temporary source is reused for
seeks. FFmpeg remains required for imports and audio processing.

## Restarting a web import

Spool downloads up to three tracks at once for podcasts, Internet Archive
folders and Yoto playlists. Imports follow the selected episode order,
natural filename order or Yoto track order, even when a later download
finishes first. Temporary downloads are discarded when you stop the import.

Closing Spool during a podcast import, rescan, YouTube import, Internet Archive folder import
or AudioVault import leaves the request in the current profile. Reopen the same
profile to resume automatically. Spool checks the source again and reuses
completed tracks. An unfinished download starts over. Keep AudioVault files
and ZIPs in place until the import finishes.

**Stop import** and **Stop rescan** cancel recovery and keep completed audio.
The pending request is a user-only JSON file containing the source URL or file
paths and import options. Treat it as private if the feed URL includes a token.
It is removed on success or explicit cancellation. A failed request can be
retried on restart or replaced by starting a new import.

While a Library track is playing or paused, the bottom bar stays available
across views. Click its title to return to the book. Use the slider or
15-second skips to move within a track. Previous and Next follow the book’s
visible track order when playback began. Stop clears the player.

## Radio

Open **Radio** above **Imports** to search [Radio Browser](https://www.radio-browser.info/)
by station name. Search works before sign-in. It sends the name to the public
directory. Spool shows working directory entries marked as direct HTTPS MP3
or AAC streams and excludes HLS and playlist links. Stations can change their
streams or restrict listening by location.

**Add to Yoto** creates a Make Your Own card with one
[streaming track](https://yoto.dev/myo/streaming-tracks/) in the connected
account. The player needs internet access. **My Yoto stations** lists stream
tracks from that account’s Make Your Own cards, including tracks in mixed
playlists. Select an online player and click **Play** beside a station.
**Stop** stops playback on the selected device. **Edit card** opens the
playlist editor. Use **Refresh** to pick up account or player changes.

## Import TXT and EPUB books

Connect the [audiobook job server](scripts/audiobooks/README.md) in Settings.
The file picker and folder drops send TXT and EPUB inputs to that server for
conversion. Finished M4Bs appear in the regular Spool library.
