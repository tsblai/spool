import hashlib
import tempfile
import threading
import unittest
from pathlib import Path
from server import Jobs, chapters


class TestBooks(unittest.TestCase):
    def test_epub(self):
        from ebooklib import epub
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "story.epub"
            book = epub.EpubBook()
            book.set_identifier("example")
            book.set_title("Our Story")
            book.set_language("en")
            book.add_author("Writer")
            book.spine = []
            for index, (title, kind, text) in enumerate([
                ("Copyright", "copyright-page", "All rights reserved. Copyright © 2026. ISBN 0000000000."),
                ("Chapter One", "chapter", "A bluebird sang in the garden on the first day of spring. " * 30),
                ("Index", "index", "Birds 123 456 789"),
            ]):
                part = epub.EpubHtml(title=title, file_name=f"{index}.xhtml")
                part.content = f'<h1>{title}</h1><p>{text}</p>'
                part.properties = []
                book.add_item(part)
                book.spine.append(part)
            book.add_item(epub.EpubNcx())
            book.add_item(epub.EpubNav())
            epub.write_epub(path, book)
            title, author, text = chapters(path, "Fallback")
            self.assertEqual((title, author), ("Our Story", "Writer"))
            self.assertIn("bluebird", " ".join(text))
            self.assertNotIn("rights reserved", " ".join(text))
            self.assertNotIn("Birds 123", " ".join(text))

    def test_resume(self):
        with tempfile.TemporaryDirectory() as tmp:
            data = b"Hello world"
            key = hashlib.sha256(b"txt" + data).hexdigest()
            jobs = Jobs(Path(tmp))
            for _ in range(2):
                jobs.submit(key, "txt", data, "My Book")
            self.assertEqual(jobs.pending.qsize(), 1)
            jobs = Jobs(Path(tmp))
            fake = lambda text, pipe: pipe.write(bytes(24000 * 4))
            threading.Thread(target=jobs.worker, args=(fake,), daemon=True).start()
            jobs.pending.join()
            self.assertEqual(Jobs(Path(tmp)).states[key], "ready")


if __name__ == "__main__":
    # Loopback integration fixture used by the Rust desktop test.
    import sys
    from server import serve
    serve(Path(sys.argv[1]), "integration-test-token", 0, lambda text, pipe: pipe.write(bytes(96000)))
