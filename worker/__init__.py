"""Local, single-process CPU photo indexer."""

import os

# ONNX Runtime reads this at import, before it can create a telemetry device ID.
os.environ["ORT_DISABLE_TELEMETRY"] = "1"
