import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import BinaryIO

import pillow_heif
from PIL import Image

from worker.library import MAX_BYTES, UploadResult, import_upload
from worker.tests.support import FIXTURES, test_catalog


class LibraryTest(unittest.TestCase):
    def setUp(self) -> None:
        temp = self.enterContext(tempfile.TemporaryDirectory())
        self.data = Path(temp).resolve()
        self.db = sqlite3.connect(self.data / "stillroom.sqlite3")
        self.addCleanup(self.db.close)
        test_catalog(self.db)

    def cli(
        self, f: BinaryIO, name: str = "", modified: str = ""
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-m", "worker.library"],
            env={
                **os.environ,
                "DATA_DIR": str(self.data),
                "PHOTO_NAME": name,
                "PHOTO_MODIFIED": modified,
            },
            stdin=f,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_cli_hashes_original_and_deduplicates_without_rewriting(self) -> None:
        original = (FIXTURES / "cat.jpg").read_bytes()
        digest = hashlib.sha256(original).hexdigest()
        with tempfile.TemporaryFile(dir=self.data) as f:
            f.write(original)
            f.flush()  # The worker must rewind seekable stdin before hashing it.
            added = self.cli(f, "..%2Ffolder%5C%00Fran%C3%A7ais%20%2B.jpg")
            self.assertEqual((added.returncode, added.stderr), (0, ""))
            self.assertEqual(json.loads(added.stdout), {"status": "added", "id": digest})
            thumb, source = map(
                Path,
                self.db.execute("SELECT thumb,source FROM photos WHERE id=?", (digest,)).fetchone(),
            )
            relative = Path(digest[:2]) / f"{digest}.jpg"
            self.assertEqual(
                {thumb, source}, {self.data / "thumbs" / relative, self.data / "sources" / relative}
            )
            before = [p.stat().st_ino for p in (thumb, source)]
            with self.db:
                self.db.execute("UPDATE photos SET excluded=1")
            duplicate = self.cli(f, "other.jpg")
        self.assertEqual((duplicate.returncode, duplicate.stderr), (0, ""))
        self.assertEqual(json.loads(duplicate.stdout), {"status": "duplicate", "id": digest})
        self.assertEqual(
            self.db.execute("SELECT filename,excluded,embedding FROM photos").fetchall(),
            [("Français +.jpg", 1, None)],
        )
        self.assertEqual([p.stat().st_ino for p in (thumb, source)], before)
        self.assertEqual(set(self.data.rglob("*.jpg")), {thumb, source})
        self.assertNotEqual(source.read_bytes(), original)

    def test_reupload_only_improves_date_evidence_and_never_uses_server_mtime(self) -> None:
        query = "SELECT captured_at,date_source FROM photos"
        with tempfile.TemporaryFile(dir=self.data) as f:
            Image.new("RGB", (40, 20)).save(f, "PNG")
            f.flush()
            added = import_upload(self.db, self.data, f, "cat.png", "2025-02-29")
            self.assertEqual(self.db.execute(query).fetchone(), (None, None))
            duplicate = {"status": "duplicate", "id": added["id"]}
            uploaded = self.cli(f, "cat.png", "2025-03-04")
            self.assertEqual(json.loads(uploaded.stdout), duplicate)
            self.assertEqual(self.db.execute(query).fetchone(), ("2025-03-04", "file"))
            self.assertEqual(
                import_upload(self.db, self.data, f, "Screenshot_20230302_012345.png"), duplicate
            )
            self.assertEqual(self.db.execute(query).fetchone(), ("2023-03-02", "filename_day"))
            name = "folder%5CIMG_20200618_012345.png"
            self.assertEqual(import_upload(self.db, self.data, f, name), duplicate)
            self.assertEqual(self.db.execute(query).fetchone(), ("2020-06-18T01:23:45", "filename"))
            before = self.db.total_changes
            self.assertEqual(
                import_upload(self.db, self.data, f, "cat.png", "2026-03-01"), duplicate
            )
            self.assertEqual(self.db.total_changes, before)
            self.assertEqual(
                self.db.execute("SELECT filename FROM photos").fetchone(), ("cat.png",)
            )

    def test_duplicate_enriches_an_old_row_without_changing_reviews_or_files(self) -> None:
        with tempfile.TemporaryFile(dir=self.data) as f:
            exif = Image.Exif()
            exif[36867] = "2004:11:12 23:14:15"
            exif[36881] = "bad"
            Image.new("RGB", (40, 20)).save(f, "JPEG", exif=exif)
            f.flush()
            added = import_upload(self.db, self.data, f, "IMG_20190203_010203.jpg")
            paths = [Path(p) for p in self.db.execute("SELECT source,thumb FROM photos").fetchone()]
            before = [p.stat().st_ino for p in paths]
            with self.db:
                self.db.execute("""UPDATE photos SET captured_at='2019-02-03T01:02:03',
                    date_source='filename',date_override='1998-02-01',excluded=1,
                    embedding=x'02',model='done'""")
            result = import_upload(self.db, self.data, f, "other.jpg", "2022-10-11")
            self.assertEqual(result, {"status": "duplicate", "id": added["id"]})
            self.assertEqual(
                self.db.execute("""SELECT captured_at,date_source,date_override,excluded,
                    embedding,model FROM photos""").fetchone(),
                ("2004-11-12T23:14:15", "camera", "1998-02-01", 1, b"\x02", "done"),
            )
            self.assertEqual([p.stat().st_ino for p in paths], before)

    def test_reupload_identifies_a_legacy_edit_date_but_preserves_an_unexplained_one(self) -> None:
        with tempfile.TemporaryFile(dir=self.data) as f:
            exif = Image.Exif()
            exif[306] = "2022:06:23 23:10:17"
            exif[36881] = "-03:00"
            Image.new("RGB", (40, 20)).save(f, "JPEG", exif=exif)
            f.flush()
            import_upload(self.db, self.data, f, "cat.jpg")
            query = "SELECT captured_at,date_source FROM photos"
            with self.db:
                self.db.execute("""UPDATE photos SET date_source=NULL,
                    captured_at='2022-06-23T23:10:17-03:00'""")
            import_upload(self.db, self.data, f, "cat.jpg")
            self.assertEqual(self.db.execute(query).fetchone(), ("2022-06-23T23:10:17", "modified"))
            with self.db:
                self.db.execute("UPDATE photos SET date_source=NULL,captured_at='2001-02-03'")
            import_upload(self.db, self.data, f, "IMG_20150102_123456.jpg", "2025-07-08")
            self.assertEqual(self.db.execute(query).fetchone(), ("2001-02-03", None))

    def test_missing_derivative_and_deleted_id_can_be_uploaded_again(self) -> None:
        with tempfile.TemporaryFile(dir=self.data) as f:
            image = Image.new("RGB", (40, 20), "red")
            exif = Image.Exif()
            exif[36867] = "2022:06:23 23:10:17"
            image.save(f, "JPEG", exif=exif)
            f.flush()
            added = import_upload(self.db, self.data, f, "cat.jpg")
            digest = added["id"]
            thumb, source = map(Path, self.db.execute("SELECT thumb,source FROM photos").fetchone())
            with self.db:
                self.db.execute("UPDATE photos SET excluded=1, model='reviewed', embedding=x'01'")
                self.db.execute(
                    """INSERT INTO regions(id,photo_id,kind,x,y,w,h)
                       VALUES ('reviewed',?,'cat',0,0,1,1)""",
                    (digest,),
                )
                self.db.execute("INSERT INTO labels VALUES ('reviewed','Rosa')")
            source.unlink()
            self.assertEqual(import_upload(self.db, self.data, f, "new.jpg"), added)
            self.assertTrue(source.is_file() and thumb.is_file())
            self.assertEqual(
                self.db.execute("SELECT filename,excluded,model,embedding FROM photos").fetchall(),
                [("cat.jpg", 1, "reviewed", b"\x01")],
            )
            self.assertEqual(self.db.execute("SELECT name FROM labels").fetchall(), [("Rosa",)])

            with self.db:
                self.db.execute("DELETE FROM labels")
                self.db.execute("DELETE FROM regions")
                self.db.execute(
                    """UPDATE photos SET available=0, excluded=0, embedding=NULL, model='',
                       captured_at=NULL, date_source=NULL, width=0, height=0,
                       filename=NULL, source='', thumb=''"""
                )
            source.unlink()
            thumb.unlink()
            self.assertEqual(import_upload(self.db, self.data, f, "restored.jpg"), added)
            self.assertTrue(source.is_file() and thumb.is_file())
            self.assertEqual(
                self.db.execute(
                    """SELECT id,available,excluded,model,embedding,
                              captured_at,date_source,width,height,filename FROM photos"""
                ).fetchall(),
                [(digest, 1, 0, "", None, "2022-06-23T23:10:17", "camera", 40, 20, "restored.jpg")],
            )
            self.assertEqual(self.db.execute("SELECT name FROM labels").fetchall(), [])

    def test_invalid_uploads_fail_without_publishing(self) -> None:
        for kind in ("corrupt", "GIF", "bytes", "pixels"):
            with self.subTest(kind=kind), tempfile.TemporaryFile(dir=self.data) as f:
                if kind == "corrupt":
                    f.write(b"The photo body should not appear in the error.")
                elif kind == "GIF":
                    Image.new("RGB", (40, 20)).save(f, "GIF")
                elif kind == "bytes":
                    f.truncate(MAX_BYTES + 1)
                else:
                    Image.new("1", (8001, 8000)).save(f, "PNG")
                f.flush()
                failed = self.cli(f)
                self.assertEqual((failed.returncode, failed.stdout, failed.stderr), (2, "", ""))
        self.assertIsNone(self.db.execute("SELECT 1 FROM photos").fetchone())
        self.assertFalse((self.data / "sources").exists())
        self.assertFalse((self.data / "thumbs").exists())

    def test_derivative_io_failure_is_not_an_invalid_upload(self) -> None:
        (self.data / "sources").touch()
        with (FIXTURES / "cat.jpg").open("rb") as f:
            failed = self.cli(f)
        self.assertEqual((failed.returncode, failed.stdout), (1, ""))
        self.assertIsNone(self.db.execute("SELECT 1 FROM photos").fetchone())

    def test_normalization_keeps_capture_time_and_upright_dimensions(self) -> None:
        image = Image.new("RGB", (3000, 1000), "red")
        exif = Image.Exif()
        exif[274] = 6
        exif[0x8769] = {36867: "2022:06:23 23:10:17", 36881: "+01:00"}
        result = self.import_image(image, "JPEG", exif=exif)
        taken, width, height, filename, thumb, source = self.db.execute(
            "SELECT captured_at,width,height,filename,thumb,source FROM photos WHERE id=?",
            (result["id"],),
        ).fetchone()
        self.assertEqual(
            (taken, width, height, filename), ("2022-06-23T23:10:17+01:00", 1000, 3000, None)
        )
        for path, max_edge in ((thumb, 512), (source, 2560)):
            with Image.open(path) as derived:
                self.assertGreater(derived.height, derived.width)
                self.assertEqual(max(derived.size), max_edge)
                self.assertEqual(derived.format, "JPEG")
                self.assertFalse(derived.getexif())

    def test_heif_and_transparent_16_bit_png_are_supported(self) -> None:
        pillow_heif.register_heif_opener()
        self.import_image(Image.new("RGB", (40, 20), "red"), "HEIF")
        gray = Image.new("I;16", (64, 16))
        for i, tone in enumerate((512, 32768, 32769, 65535)):
            gray.paste(Image.new("I;16", (16, 16), tone), (16 * i, 0))
        result = self.import_image(gray, "PNG", transparency=32769)
        (source,) = self.db.execute(
            "SELECT source FROM photos WHERE id=?", (result["id"],)
        ).fetchone()
        with Image.open(source) as derived:
            gray8 = derived.convert("L")
            for i, expected in enumerate((2, 128, 255, 255)):
                actual = gray8.getpixel((16 * i + 8, 8))
                assert isinstance(actual, int)
                self.assertAlmostEqual(actual, expected, delta=3)

    def import_image(self, image: Image.Image, format: str, **params: object) -> UploadResult:
        with tempfile.TemporaryFile(dir=self.data) as f:
            image.save(f, format, **params)
            f.flush()
            return import_upload(self.db, self.data, f)
