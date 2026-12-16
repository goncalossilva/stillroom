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
            self.enterContext(patch.object(models, "MANIFEST_PATH", manifest))
            root = Path(tmp) / "models"
            path = root / "embeddinggemma.litertlm"
            for invalid in (
                {**artifact, "sha256": "0" * 64},
                {**artifact, "bytes": len(data) + 1},
                {**artifact, "bytes": len(data) - 1},
            ):
                with self.subTest(artifact=invalid):
                    manifest.write_text(json.dumps({"embeddinggemma": invalid}))
                    with (
                        patch("urllib.request.urlopen", return_value=BytesIO(data)),
                        self.assertRaises(ValueError),
                    ):
                        models.install(root)
                    self.assertEqual(list(root.iterdir()), [])
            manifest.write_text(json.dumps({"embeddinggemma": artifact}))
            with patch("urllib.request.urlopen", return_value=BytesIO(data)):
                models.install(root)
            self.assertEqual(path.read_bytes(), data)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o444)
