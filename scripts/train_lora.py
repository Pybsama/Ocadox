#!/usr/bin/env python3
"""Train a LoRA adapter on Ocadox's verified examples (the night shift's default trainer).

    python scripts/train_lora.py --base Qwen/Qwen2.5-Coder-14B-Instruct --data train.jsonl --out adapter/

The data is what Ocadox exports: one {"messages": [...]} conversation per line,
taken only from steps whose work passed your checks, got merged, or won a
tournament.

Needs a CUDA GPU and:  pip install torch transformers peft trl datasets bitsandbytes
Uses Unsloth instead when it's installed (faster, less memory):  pip install unsloth

On a 24 GB card, QLoRA handles models up to about 14B comfortably; 27-32B
models barely fit for training even at 4-bit.
"""
import argparse
import json
import sys


def load(path):
    rows = []
    with open(path, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            msgs = row.get("messages")
            if not isinstance(msgs, list) or not any(m.get("role") == "assistant" for m in msgs):
                raise SystemExit(f"{path}:{n}: expected {{\"messages\": [...]}} with at least one assistant turn")
            rows.append({"messages": [{"role": m["role"], "content": str(m.get("content", ""))} for m in msgs]})
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True, help="Hugging Face model id or local path")
    ap.add_argument("--data", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--epochs", type=float, default=2)
    ap.add_argument("--max-len", type=int, default=4096)
    ap.add_argument("--lr", type=float, default=2e-4)
    ap.add_argument("--rank", type=int, default=16)
    ap.add_argument("--dry-run", action="store_true", help="check the data and exit")
    a = ap.parse_args()

    rows = load(a.data)
    print(f"{len(rows)} examples from {a.data}")
    if a.dry_run or not rows:
        return

    from datasets import Dataset

    try:
        from unsloth import FastLanguageModel  # noqa: F401
        use_unsloth = True
    except ImportError:
        use_unsloth = False

    if use_unsloth:
        from unsloth import FastLanguageModel
        model, tok = FastLanguageModel.from_pretrained(a.base, max_seq_length=a.max_len, load_in_4bit=True)
        model = FastLanguageModel.get_peft_model(
            model, r=a.rank, lora_alpha=a.rank * 2, lora_dropout=0,
            target_modules=["q_proj", "k_proj", "v_proj", "o_proj", "gate_proj", "up_proj", "down_proj"],
            use_gradient_checkpointing="unsloth",
        )
    else:
        import torch
        from peft import LoraConfig, get_peft_model, prepare_model_for_kbit_training
        from transformers import AutoModelForCausalLM, AutoTokenizer, BitsAndBytesConfig
        tok = AutoTokenizer.from_pretrained(a.base)
        model = AutoModelForCausalLM.from_pretrained(
            a.base,
            quantization_config=BitsAndBytesConfig(load_in_4bit=True, bnb_4bit_quant_type="nf4", bnb_4bit_compute_dtype=torch.bfloat16),
            device_map="auto",
        )
        model = prepare_model_for_kbit_training(model)
        model = get_peft_model(model, LoraConfig(
            r=a.rank, lora_alpha=a.rank * 2, lora_dropout=0.05, task_type="CAUSAL_LM",
            target_modules=["q_proj", "k_proj", "v_proj", "o_proj", "gate_proj", "up_proj", "down_proj"],
        ))
    if tok.pad_token is None:
        tok.pad_token = tok.eos_token

    texts = [tok.apply_chat_template(r["messages"], tokenize=False) for r in rows]
    ds = Dataset.from_dict({"text": texts})

    from trl import SFTConfig, SFTTrainer
    cfg = SFTConfig(
        output_dir=a.out + ".work", num_train_epochs=a.epochs, learning_rate=a.lr,
        per_device_train_batch_size=1, gradient_accumulation_steps=8,
        logging_steps=5, save_strategy="no", report_to=[], bf16=True,
        max_length=a.max_len, dataset_text_field="text",
    )
    try:
        trainer = SFTTrainer(model=model, args=cfg, train_dataset=ds, processing_class=tok)
    except TypeError:  # older trl
        trainer = SFTTrainer(model=model, args=cfg, train_dataset=ds, tokenizer=tok)
    trainer.train()
    model.save_pretrained(a.out)
    tok.save_pretrained(a.out)
    print(f"Saved adapter to {a.out}")


if __name__ == "__main__":
    sys.exit(main())
