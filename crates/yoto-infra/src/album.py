"""Edit only the Album field on a private, disposable Spool lease."""
import os
import sys

import mutagen
from mutagen.id3 import ID3, TALB
from mutagen.mp4 import MP4
from mutagen.mp3 import MP3
from mutagen.id3._util import BitPaddedInt
from mutagen.asf import ASF


def restore_chapters(path, order):
    """Mutagen sorts frames by length. Restore CHAP order in its fresh v2.4 tag."""
    with open(path, "r+b") as stream:
        header = stream.read(10)
        if header[:6] != b"ID3\x04\x00\x00":
            raise ValueError("Unexpected ID3 header")
        frames = stream.read(BitPaddedInt(header[6:]))
        pos = 0
        blocks = []
        chapters = {}
        while pos < len(frames) and frames[pos]:
            end = pos + 10 + BitPaddedInt(frames[pos+4:pos+8])
            if end > len(frames):
                raise ValueError("Invalid ID3 frame size")
            frame = frames[pos:end]
            if frame.startswith(b"CHAP"):
                chapters[frame[10:].split(b"\0", 1)[0].decode("latin1")] = frame
                blocks.append(None)
            else:
                blocks.append(frame)
            pos = end
        if set(order) != chapters.keys():
            raise ValueError("Chapter verification failed")
        ids = iter(order)
        data = b"".join(block if block is not None else chapters[next(ids)] for block in blocks)
        if len(data) != pos:
            raise ValueError("Invalid chapter block")
        stream.seek(10)
        stream.write(data)


path, title = sys.argv[1], os.environ["SPOOL_ALBUM"]
audio = mutagen.File(path)
if audio is None:
    raise ValueError("Unsupported audio container")
if audio.tags is None:
    audio.add_tags()
tags = audio.tags
if isinstance(tags, ID3):
    tags.delall("TALB")
    if title:
        tags.add(TALB(encoding=3, text=[title]))
    read = lambda f: str(f.tags.get("TALB", ""))
else:
    key = "©alb" if isinstance(audio, MP4) else "WM/AlbumTitle" if isinstance(audio, ASF) else "album"
    if title:
        tags[key] = [title]
    elif key in tags:
        del tags[key]
    read = lambda f: str(f.tags.get(key, [""])[0])
order = [c.element_id for c in tags.getall("CHAP")] if isinstance(audio, MP3) else []
audio.save()
if len(order) > 1:
    restore_chapters(path, order)
if read(mutagen.File(path)) != title:
    raise ValueError("Album verification failed")
