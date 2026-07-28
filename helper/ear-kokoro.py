#!/usr/bin/env python
"""ear-kokoro: long-running Kokoro synthesis worker.

Reads one JSON job per stdin line: {"text", "voice", "out"}.
Writes one JSON reply per line: {"ok": path} | {"err": message}.
Model dir is argv[1] (contains kokoro-v1.0.onnx + voices-v1.0.bin).
"""
import json
import sys

import soundfile as sf
from kokoro_onnx import Kokoro


def lang_for(voice: str) -> str:
    return "en-gb" if voice.startswith("b") else "en-us"


def main() -> int:
    model_dir = sys.argv[1]
    kokoro = Kokoro(f"{model_dir}/kokoro-v1.0.onnx", f"{model_dir}/voices-v1.0.bin")
    print(json.dumps({"ready": True}), flush=True)
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            job = json.loads(line)
            samples, sr = kokoro.create(
                job["text"], voice=job["voice"], lang=lang_for(job["voice"])
            )
            sf.write(job["out"], samples, sr)
            print(json.dumps({"ok": job["out"]}), flush=True)
        except Exception as e:  # keep serving after a bad chunk
            print(json.dumps({"err": str(e)}), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
