"""Private Spool audiobook queue for a tts-audiobook-tool project."""
import fcntl
import hashlib
import hmac
import json
import os
from pathlib import Path
import queue
import re
import shutil
import subprocess
import threading
import traceback
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def chapters(source, title):
    if source.suffix == ".txt":
        return title, "", [source.read_text(encoding="utf-8-sig").strip()]
    from reader.parsers.epub_parser import EPUBParser
    from reader.text_processing.content_classifier import ContentClassifier

    with zipfile.ZipFile(source) as archive:
        if sum(f.file_size for f in archive.infolist()) > 256 << 20:
            raise ValueError("Expanded EPUB too large")
    book = EPUBParser().parse_all_chapters(source)
    classifier = ContentClassifier()
    first, end = classifier.find_content_boundaries(book.chapters)
    sections = []
    for chapter in book.chapters[first:end]:
        types = set((chapter.get("epub_type", "") + " " + chapter.get("guide_type", "")).split())
        if not types.intersection({"cover", "copyright-page", "toc", "titlepage", "index", "bibliography"}):
            sections.append(chapter["content"].strip())
    return book.title or title, book.metadata.get("author", ""), sections


def render(source, output, title, synthesize, progress):
    title, author, sections = chapters(source, title)
    sections = [s for s in sections if s]
    if not sections:
        raise ValueError("No book text after cleanup")
    cmd = ["ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "f32le", "-ar", "24000",
           "-ac", "1", "-i", "pipe:0", "-c:a", "aac", "-b:a", "64k",
           "-metadata", "title=" + title, "-metadata", "album=" + title,
           "-metadata", "artist=" + author, "-f", "mp4", str(output)]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE) as encoder:
        try:
            for i, section in enumerate(sections, 1):
                progress(f"Narrating section {i} of {len(sections)}")
                synthesize(section, encoder.stdin)
                encoder.stdin.write(bytes(24000 * 4))
            encoder.stdin.close()
            if encoder.wait():
                raise RuntimeError("M4B encoding failed")
        except BaseException:
            encoder.kill()
            raise


def load_voice(project_dir):
    """Use upstream's server project and non-streaming generation without an audio device."""
    import numpy as np
    from tts_audiobook_tool.server.server import (
        Tts,
        Prefs, ProjectLoadUtil, PhraseGrouper, Server, SglOmniUtil,
        get_blocking_issues_error, is_missing_required_transcript,
    )
    from tts_audiobook_tool.app_support.audio_cpp_util import AudioCppUtil
    from tts_audiobook_tool.app_support.remote_tts_discovery import RemoteTtsDiscovery

    prefs = Prefs.load()
    for api in (RemoteTtsDiscovery, AudioCppUtil, SglOmniUtil):
        api.set_base_url(prefs.remote_tts_url)
    project = ProjectLoadUtil.load_using_dir_path(project_dir or prefs.project_dir,
                                                 prompt_on_warnings=False, prompt_on_migration=False)
    if isinstance(project, str):
        raise RuntimeError(project)
    if is_missing_required_transcript(project):
        raise RuntimeError("Configure a voice transcript in tts-audiobook-tool")
    Tts.bind_project(project, refresh=True)
    issue = get_blocking_issues_error(project, Tts.get_instance())
    if issue:
        raise RuntimeError(issue)

    class FileOutput:
        def __init__(self, pipe):
            self.pipe = pipe

        def append(self, sound, text):
            samples = sound.data
            if samples.ndim > 1:
                samples = samples.mean(axis=0)
            if sound.sr != 24000:
                n = len(samples)
                samples = np.interp(np.linspace(0, n - 1, round(n * 24000 / sound.sr)),
                                    np.arange(n), samples)
            self.pipe.write(samples.astype("<f4").tobytes())
            return 0, len(samples)

        def set_first_audio_output_callback(self, *_):
            pass

    class Renderer(Server):
        def __init__(self, pipe):
            self._project = project
            self._audio_stream = FileOutput(pipe)
            self._generation_id = 0

        def log_tts_inference_start(self, **kwargs):
            pass

    def synthesize(text, pipe):
        renderer = Renderer(pipe)
        Tts.clear_continuation()
        groups = PhraseGrouper.text_to_groups(text, project.max_words,
                                              project.segmentation_strategy, project.language_code)
        if not groups:
            raise ValueError("Empty section")
        for group in groups:
            if not renderer.generate_non_streaming_output(group.text, group, 0):
                raise RuntimeError("TTS failed")
    return synthesize


class Jobs:
    def __init__(self, root):
        self.root = root
        root.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.lock = threading.Lock()
        self.pending = queue.Queue()
        self.states = {}
        for source in sorted(root.glob("*.source.*"), key=lambda p: p.stat().st_mtime):
            key = source.name.split(".")[0]
            if self.result(key).exists():
                self.states[key] = "ready"
            else:
                self.enqueue(source)

    def result(self, key):
        return self.root / (key + ".m4b")

    def enqueue(self, source):
        self.states[source.name.split(".")[0]] = "queued"
        self.pending.put(source)

    def submit(self, key, ext, data, title):
        if hashlib.sha256(ext.encode() + data).hexdigest() != key:
            raise ValueError("Digest mismatch")
        with self.lock:
            if self.states.get(key) in (None, "failed"):
                path = self.root / f"{key}.source.{ext}"
                tmp = self.root / (key + ".upload")
                (self.root / (key + ".title")).write_text(title, encoding="utf-8")
                tmp.write_bytes(data)
                tmp.replace(path)
                self.enqueue(path)
            return self.states[key]

    def worker(self, synthesize):
        while True:
            source = self.pending.get()
            key = source.name.split(".")[0]
            try:
                self.states[key] = "Preparing book"
                tmp = self.root / (key + ".partial")
                render(source, tmp, (self.root / (key + ".title")).read_text(encoding="utf-8"), synthesize, lambda s: self.states.update({key: s}))
                tmp.replace(self.result(key))
                self.states[key] = "ready"
            except Exception:
                traceback.print_exc()
                self.states[key] = "failed"
            finally:
                self.pending.task_done()


class Handler(BaseHTTPRequestHandler):
    def reply(self, state):
        body = json.dumps({"status": state}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_api(self):
        self.connection.settimeout(120)
        if not hmac.compare_digest(self.headers.get("Authorization", ""), "Bearer " + self.server.token):
            return self.send_error(401)
        if self.path == "/health" and self.command == "GET":
            return self.reply("spool-books-v1")
        match = re.fullmatch(r"/jobs/([a-f0-9]{64})(?:/(txt|epub|audio))?", self.path)
        if not match:
            return self.send_error(404)
        key, action = match.groups()
        jobs = self.server.jobs
        if self.command == "PUT" and action in ("txt", "epub"):
            try:
                size = int(self.headers["Content-Length"])
                if not 0 < size <= 64 << 20:
                    return self.send_error(413)
                title = bytes.fromhex(self.headers["X-Book-Title"]).decode("utf-8")
                return self.reply(jobs.submit(key, action, self.rfile.read(size), title))
            except (ValueError, TypeError, KeyError):
                return self.send_error(400)
        with jobs.lock:
            state = jobs.states.get(key)
            if not state:
                return self.send_error(404)
            if self.command == "DELETE" and not action and state in ("ready", "failed"):
                for file in jobs.root.glob(key + ".*"):
                    file.unlink(missing_ok=True)
                del jobs.states[key]
                return self.reply("removed")
            if self.command == "GET" and not action:
                return self.reply(state)
            if self.command != "GET" or action != "audio" or state != "ready":
                return self.send_error(409)
            audio = jobs.result(key).open("rb")
        with audio:
            self.send_response(200)
            self.send_header("Content-Type", "audio/mp4")
            self.send_header("Content-Length", str(os.fstat(audio.fileno()).st_size))
            self.end_headers()
            shutil.copyfileobj(audio, self.wfile)

    do_GET = do_PUT = do_DELETE = handle_api


def serve(root, token, port, synthesize):
    os.umask(0o077)
    if len(token) < 20:
        raise ValueError("Set SPOOL_BOOK_TOKEN to a private token of at least 20 characters")
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (root.parent / (root.name + ".lock")).open("a") as lock, ThreadingHTTPServer(("127.0.0.1", port), Handler) as http:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        http.token = token
        http.jobs = Jobs(root)
        threading.Thread(target=http.serve_forever, daemon=True).start()
        print(f"Spool audiobook server listening on 127.0.0.1:{http.server_port}", flush=True)
        http.jobs.worker(synthesize)


if __name__ == "__main__":
    from tts_audiobook_tool.start import Start

    class BookServer(Start):
        def start_app_or_server(self):
            from reader.parsers.epub_parser import EPUBParser
            from reader.text_processing.content_classifier import ContentClassifier
            if not shutil.which("ffmpeg"):
                raise RuntimeError("Install FFmpeg before starting the audiobook server")
            if not self.is_server:
                raise ValueError("Use --server")
            serve(Path.home() / ".local/share/spool-books", os.environ["SPOOL_BOOK_TOKEN"],
                  self.server_port, load_voice(self.project_path))

    BookServer().start()
