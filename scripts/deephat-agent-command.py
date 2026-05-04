#!/usr/bin/env python3
import json
import sys


def extract_json(text: str):
    text = text.strip()
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    start = text.find("{")
    end = text.rfind("}")
    if start >= 0 and end > start:
        return json.loads(text[start : end + 1])
    raise ValueError("model output did not contain JSON")


def main():
    request = json.load(sys.stdin)
    model_path = request["model_path"]

    try:
        import torch
        from transformers import AutoModelForCausalLM, AutoTokenizer
    except ImportError as error:
        raise SystemExit(
            "Missing Python inference dependencies. Install torch and transformers, "
            "or use AEGIS_LLM_PROVIDER=openai-compatible with an existing local server."
        ) from error

    tokenizer = AutoTokenizer.from_pretrained(model_path, trust_remote_code=True)
    model_kwargs = {
        "dtype": "auto",
        "device_map": "auto" if torch.cuda.is_available() else None,
        "low_cpu_mem_usage": True,
        "trust_remote_code": True,
    }
    try:
        model = AutoModelForCausalLM.from_pretrained(model_path, **model_kwargs)
    except TypeError as error:
        if "dtype" not in str(error):
            raise
        model_kwargs["torch_dtype"] = model_kwargs.pop("dtype")
        model = AutoModelForCausalLM.from_pretrained(model_path, **model_kwargs)
    model.eval()

    messages = [
        {"role": "system", "content": request["system"]},
        {"role": "user", "content": request["user"]},
    ]
    prompt = tokenizer.apply_chat_template(messages, tokenize=False, add_generation_prompt=True)
    inputs = tokenizer(prompt, return_tensors="pt").to(model.device)
    output = model.generate(
        **inputs,
        max_new_tokens=768,
        do_sample=False,
        pad_token_id=tokenizer.eos_token_id,
    )
    generated = output[0][inputs["input_ids"].shape[-1] :]
    content = tokenizer.decode(generated, skip_special_tokens=True)
    plan = extract_json(content)
    print(json.dumps(plan), flush=True)


if __name__ == "__main__":
    main()
