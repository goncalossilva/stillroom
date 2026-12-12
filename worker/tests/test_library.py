import os
import shutil
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from PIL import Image

from worker.index import worker_tables
from worker.library import UnsafeScan, reconcile
from worker.tests.support import FIXTURES, test_catalog


class LibraryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.enterContext(patch.dict(os.environ, {"LIBRARY_MARKER": ""}))
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root, self.data = (Path(temp.name) / x for x in ("photos", "data"))
        self.root.mkdir()
        self.data.mkdir()
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        test_catalog(self.db)
        worker_tables(self.db)
        self.cat = self.root / "kitten.jpg"
        shutil.copyfile(FIXTURES / "cat.jpg", self.cat)

    def test_duplicates_rename_and_reappearance_keep_review(self) -> None:
        twin = self.root / "copy.jpg"
        shutil.copyfile(self.cat, twin)
        (self.root / "out").symlink_to(self.data, target_is_directory=True)
        (self.root / "external.jpg").symlink_to(FIXTURES / "astronaut.jpg")
        reconcile(self.db, self.root, self.data, 0)
        digest, thumb = self.db.execute("SELECT id,thumb FROM photos").fetchone()
        self.assertEqual(self.db.execute("SELECT COUNT(*) FROM paths").fetchone(), (2,))
        self.db.execute("UPDATE photos SET excluded=1")
        self.cat.rename(self.root / "new.jpg")
        twin.unlink()
        reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(
            self.db.execute("SELECT path,photo_id FROM paths").fetchall(), [("new.jpg", digest)]
        )
        shutil.copyfile(FIXTURES / "astronaut.jpg", self.root / "person.jpg")
        (self.root / "new.jpg").unlink()
        reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(
            self.db.execute("SELECT available FROM photos WHERE id=?", (digest,)).fetchone(), (0,)
        )
        self.assertFalse(Path(thumb).exists())
        shutil.copyfile(FIXTURES / "cat.jpg", self.cat)
        reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(
            self.db.execute(
                "SELECT available,excluded FROM photos WHERE id=?", (digest,)
            ).fetchone(),
            (1, 1),
        )
        self.assertTrue(Path(thumb).is_file())
        self.assertEqual(reconcile(self.db, self.root, self.data, 0).indexed, 0)

    def test_existing_path_without_fingerprint_is_checked_and_cached(self) -> None:
        reconcile(self.db, self.root, self.data, 0)
        digest = self.db.execute("SELECT id FROM photos").fetchone()[0]
        # A previous catalog can have a path without its cache entry.
        self.db.execute("DELETE FROM paths")
        self.db.execute("INSERT INTO paths(path,photo_id) VALUES ('kitten.jpg', ?)", (digest,))
        with patch("worker.library.derive", side_effect=AssertionError("derivatives exist")):
            self.assertEqual(reconcile(self.db, self.root, self.data, 0).indexed, 1)
        with patch("worker.library.hashlib.file_digest", side_effect=AssertionError("unchanged")):
            self.assertEqual(reconcile(self.db, self.root, self.data, 0).indexed, 0)

        shutil.copyfile(FIXTURES / "astronaut.jpg", self.cat)
        self.assertEqual(reconcile(self.db, self.root, self.data, 0).indexed, 1)
        self.assertNotEqual(self.db.execute("SELECT photo_id FROM paths").fetchone(), (digest,))
        self.assertEqual(
            self.db.execute("SELECT available FROM photos WHERE id=?", (digest,)).fetchone(), (0,)
        )
        self.assertEqual(reconcile(self.db, self.root, self.data, 0).indexed, 0)

    def test_remounted_library_can_adopt_a_marker_after_verifying_originals(self) -> None:
        reconcile(self.db, self.root, self.data, 0)
        self.db.execute("UPDATE photos SET excluded=1")
        original = self.db.execute("SELECT identity FROM worker_mount").fetchone()
        self.root.rename(self.root.with_suffix(".offline"))
        self.root.mkdir()
        with self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)

        marker = self.root / ".stillroom-library-id"
        marker.write_text("family-123\n")
        self.enterContext(patch.dict(os.environ, {"LIBRARY_MARKER": "family-123"}))
        with self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)
        shutil.copyfile(FIXTURES / "astronaut.jpg", self.cat)
        with self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(self.db.execute("SELECT identity FROM worker_mount").fetchone(), original)
        self.assertEqual(
            self.db.execute("SELECT available,excluded FROM photos").fetchall(), [(1, 1)]
        )

        shutil.copyfile(FIXTURES / "cat.jpg", self.cat)
        reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(
            self.db.execute("SELECT identity FROM worker_mount").fetchone(), ("marker:family-123",)
        )
        with patch("worker.library.hashlib.file_digest", side_effect=AssertionError("unchanged")):
            self.assertEqual(reconcile(self.db, self.root, self.data, 0).indexed, 0)
        marker.write_text("other")
        with patch.dict(os.environ, {"LIBRARY_MARKER": "other"}), self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)

    def test_empty_marked_library_retires_last_photo_only_after_marker_is_restored(self) -> None:
        marker = self.root / ".stillroom-library-id"
        marker.write_text("family-123\n")
        self.enterContext(patch.dict(os.environ, {"LIBRARY_MARKER": "family-123"}))
        reconcile(self.db, self.root, self.data, 0)
        thumb, source = map(Path, self.db.execute("SELECT thumb,source FROM photos").fetchone())
        self.cat.unlink()
        marker.unlink()
        with self.assertRaises(OSError):
            reconcile(self.db, self.root, self.data, 0)
        marker.write_text("another-share")
        with self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(self.db.execute("SELECT available FROM photos").fetchall(), [(1,)])
        self.assertTrue(thumb.is_file() and source.is_file())
        marker.write_text("family-123\n")
        self.assertEqual(reconcile(self.db, self.root, self.data, 0).missing, 1)
        self.assertEqual(self.db.execute("SELECT available FROM photos").fetchall(), [(0,)])
        self.assertEqual(self.db.execute("SELECT count(*) FROM paths").fetchone(), (0,))
        self.assertFalse(thumb.exists() or source.exists())

    def test_empty_unmarked_root_requires_positive_local_filesystem_evidence(self) -> None:
        reconcile(self.db, self.root, self.data, 0)
        self.cat.unlink()
        with (
            patch("worker.library.local_filesystem", return_value=False),
            self.assertRaises(UnsafeScan),
        ):
            reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(self.db.execute("SELECT available FROM photos").fetchall(), [(1,)])
        with patch("worker.library.local_filesystem", return_value=True):
            self.assertEqual(reconcile(self.db, self.root, self.data, 0).missing, 1)
        self.assertEqual(self.db.execute("SELECT available FROM photos").fetchall(), [(0,)])

    def test_replaced_missing_and_unfinished_mount_preserve_catalog(self) -> None:
        reconcile(self.db, self.root, self.data, 0)
        self.cat.write_bytes(b"not yet a complete photo")
        with (
            patch(
                "worker.library.time.sleep",
                side_effect=lambda _: self.cat.write_bytes(b"more partial data"),
            ),
            self.assertRaises(UnsafeScan),
        ):
            reconcile(self.db, self.root, self.data, 5)
        with self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)
        self.root.rename(self.root.with_suffix(".offline"))
        with self.assertRaises(OSError):
            reconcile(self.db, self.root, self.data, 0)
        self.root.mkdir()
        shutil.copyfile(FIXTURES / "astronaut.jpg", self.root / "unrelated.jpg")
        with self.assertRaises(UnsafeScan):
            reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(self.db.execute("SELECT available FROM photos").fetchall(), [(1,)])
        self.assertEqual(self.db.execute("SELECT path FROM paths").fetchall(), [("kitten.jpg",)])

    def test_tree_enumeration_error_cannot_remove_unvisited_paths(self) -> None:
        reconcile(self.db, self.root, self.data, 0)
        self.cat.unlink()
        shutil.copyfile(FIXTURES / "astronaut.jpg", self.root / "valid.jpg")
        with (
            patch.object(os, "scandir", side_effect=PermissionError("share unavailable")),
            self.assertRaises((OSError, UnsafeScan)),
        ):
            reconcile(self.db, self.root, self.data, 0)
        self.assertEqual(self.db.execute("SELECT available FROM photos").fetchall(), [(1,)])

    def test_images_are_normalized(self) -> None:
        self.cat.unlink()
        image = Image.new("RGB", (40, 20), "red")
        exif = Image.Exif()
        exif[274] = 6
        exif[0x8769] = {36867: "2022:06:23 23:10:17", 36881: "+01:00"}
        image.save(self.root / "exif.jpg", exif=exif)
        image.save(self.root / "phone.heic", "HEIF")
        gray = Image.new("I;16", (64, 16))
        for i, tone in enumerate((512, 32768, 32769, 65535)):
            gray.paste(Image.new("I;16", (16, 16), tone), (16 * i, 0))
        gray.save(self.root / "gray.png", transparency=32769)
        (self.root / "broken.png").write_bytes(b"corrupt")
        self.assertEqual(reconcile(self.db, self.root, self.data, 0).invalid, 1)
        taken, width, height, thumb, source = self.db.execute(
            "SELECT captured_at,width,height,thumb,source FROM photos WHERE captured_at IS NOT NULL"
        ).fetchone()
        self.assertEqual((taken, width, height), ("2022-06-23T23:10:17+01:00", 20, 40))
        for path in (thumb, source):
            with Image.open(path) as derived:
                self.assertEqual(derived.size, (20, 40))
                self.assertFalse(derived.getexif())
        gray_paths = self.db.execute(
            "SELECT thumb,source FROM photos JOIN paths ON photo_id=id WHERE path='gray.png'"
        ).fetchone()
        for path in gray_paths:
            with Image.open(path) as derived:
                gray8 = derived.convert("L")
                for i, expected in enumerate((2, 128, 255, 255)):
                    actual = gray8.getpixel((16 * i + 8, 8))
                    assert isinstance(actual, int)
                    self.assertAlmostEqual(actual, expected, delta=3)
        self.assertEqual(self.db.execute("SELECT count(*) FROM photos").fetchone(), (3,))
