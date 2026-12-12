#!/usr/bin/env python3
"""Turn a PEFT LoRA adapter into a GGUF adapter that Ollama and llama.cpp can load.

    python scripts/convert_lora.py --adapter adapter/ --base Qwen/Qwen2.5-Coder-14B-Instruct --out adapter.gguf

Uses llama.cpp's convert_lora_to_gguf.py. Point LLAMA_CPP_DIR at your llama.cpp
checkout (or pass --llama-cpp), and install its requirements once:
    pip install -r $LLAMA_CPP_DIR/requirements/requirements-convert_lora_to_gguf.txt
"""
import argparse
import os
import subprocess
import sys


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--adapter", required=True)
    ap.add_argument("--base", required=True, help="Hugging Face id of the base model (its config is read from the hub)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--llama-cpp", default=os.environ.get("LLAMA_CPP_DIR", ""))
    a = ap.parse_args()

    script = os.path.join(a.llama_cpp, "convert_lora_to_gguf.py") if a.llama_cpp else ""
    if not script or not os.path.isfile(script):
        raise SystemExit("Can't find llama.cpp's convert_lora_to_gguf.py. Set LLAMA_CPP_DIR to your llama.cpp folder or pass --llama-cpp.")
    cmd = [sys.executable, script, "--base-model-id", a.base, "--outfile", a.out, "--outtype", "f16", a.adapter]
    print("$", " ".join(cmd))
    return subprocess.call(cmd)


if __name__ == "__main__":
    sys.exit(main())
