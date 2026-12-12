import hashlib
import json
import stat
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
from unittest.mock import patch

from worker import models


class ModelInstallTest(unittest.TestCase):
    def test_install_checks_size_and_hash_before_publishing_weights(self) -> None:
        data = b"complete"
        artifact: models.Artifact = {
            "url": "https://example.invalid/fixture.litertlm",
            "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
            "license": "MIT",
        }
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / "artifacts.json"
            manifest.write_text(json.dumps({"embeddinggemma": artifact}))
            self.enterContext(patch.object(models, "MANIFEST_PATH", manifest))
            root = Path(tmp) / "models"
            path = root / "embeddinggemma.litertlm"
            for received, error in (
                (b"bad hash", "mismatch"),
                (data[:-1], "mismatch"),
                (data + b"!", "oversized"),
            ):
                with self.subTest(received=received):
                    with (
                        patch("urllib.request.urlopen", return_value=BytesIO(received)),
                        self.assertRaisesRegex(ValueError, error),
                    ):
                        models.install(root)
                    self.assertEqual(list(root.iterdir()), [])
            with patch("urllib.request.urlopen", return_value=BytesIO(data)):
                models.install(root)
            self.assertEqual(path.read_bytes(), data)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o444)
