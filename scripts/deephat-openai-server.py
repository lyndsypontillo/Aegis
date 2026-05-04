#!/usr/bin/env python3
import argparse
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class DeepHatServer(BaseHTTPRequestHandler):
    model = None
    tokenizer = None
    model_name = "DeepHat-V1-7B"
    generate_lock = threading.Lock()

    def do_GET(self):
        if self.path == "/health":
            self.respond({"status": "ok", "model": self.model_name})
            return
        if self.path == "/v1/models":
            self.respond(
                {
                    "object": "list",
                    "data": [{"id": self.model_name, "object": "model"}],
                }
            )
            return
        self.send_error(404)

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return

        try:
            self.handle_chat_completion()
        except Exception as error:
            print(f"chat completion failed: {error}", flush=True)
            self.respond({"error": str(error)}, status=500)

    def handle_chat_completion(self):
        length = int(self.headers.get("content-length", "0"))
        payload = json.loads(self.rfile.read(length))
        messages = payload.get("messages", [])
        prompt = self.tokenizer.apply_chat_template(
            messages,
            tokenize=False,
            add_generation_prompt=True,
        )
        temperature = float(payload.get("temperature", 0.1))
        max_new_tokens = int(payload.get("max_tokens", payload.get("max_new_tokens", 384)))
        with self.generate_lock:
            inputs = self.tokenizer(prompt, return_tensors="pt").to(self.model.device)
            prompt_tokens = inputs["input_ids"].shape[-1]
            print(
                f"chat completion request messages={len(messages)} prompt_tokens={prompt_tokens} max_new_tokens={max_new_tokens}",
                flush=True,
            )
            do_sample = temperature > 0
            eos_token_ids = [token for token in [self.tokenizer.eos_token_id, self.tokenizer.convert_tokens_to_ids("<|im_end|>")] if token is not None]
            generate_kwargs = {
                **inputs,
                "max_new_tokens": max_new_tokens,
                "do_sample": do_sample,
                "pad_token_id": self.tokenizer.pad_token_id or self.tokenizer.eos_token_id,
                "eos_token_id": eos_token_ids,
                "repetition_penalty": float(payload.get("repetition_penalty", 1.05)),
            }
            if do_sample:
                generate_kwargs["temperature"] = temperature
                generate_kwargs["top_p"] = float(payload.get("top_p", 0.9))
            output = self.model.generate(
                **generate_kwargs,
            )
            generated = output[0][prompt_tokens:]
            content = self.tokenizer.decode(generated, skip_special_tokens=True).strip()
            print(
                f"chat completion generated chars={len(content)} preview={content[:500]!r}",
                flush=True,
            )
        self.respond(
            {
                "object": "chat.completion",
                "model": payload.get("model", self.model_name),
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
            }
        )

    def respond(self, payload, status=200):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-path", default="models/DeepHat-V1-7B")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8000)
    parser.add_argument("--device", choices=["auto", "cuda", "cpu"], default="auto")
    parser.add_argument(
        "--dtype",
        choices=["auto", "float16", "bfloat16", "float32"],
        default="auto",
    )
    args = parser.parse_args()

    try:
        import torch
        from transformers import AutoModelForCausalLM, AutoTokenizer
    except ImportError as error:
        raise SystemExit(
            "Missing Python inference dependencies. Install torch and transformers, "
            "or run another OpenAI-compatible local server and set AEGIS_LLM_BASE_URL."
        ) from error

    cuda_available = torch.cuda.is_available()
    if args.device == "cuda" and not cuda_available:
        raise SystemExit("AEGIS_LLM_DEVICE=cuda requested but torch cannot see CUDA")

    use_cuda = cuda_available and args.device != "cpu"
    if use_cuda:
        torch.set_float32_matmul_precision("high")
        print(f"CUDA device: {torch.cuda.get_device_name(0)}", flush=True)

    dtype_by_name = {
        "float16": torch.float16,
        "bfloat16": torch.bfloat16,
        "float32": torch.float32,
    }
    if args.dtype == "auto":
        dtype = torch.float16 if use_cuda else torch.float32
    else:
        dtype = dtype_by_name[args.dtype]

    device_map = "auto" if use_cuda else None
    print(f"Loading DeepHat tokenizer from {args.model_path}", flush=True)
    DeepHatServer.tokenizer = AutoTokenizer.from_pretrained(args.model_path, trust_remote_code=True)
    print(
        f"Loading DeepHat model from {args.model_path} with dtype={dtype}, device_map={device_map}",
        flush=True,
    )
    DeepHatServer.model = AutoModelForCausalLM.from_pretrained(
        args.model_path,
        torch_dtype=dtype,
        device_map=device_map,
        low_cpu_mem_usage=True,
        trust_remote_code=True,
    )
    if not use_cuda:
        DeepHatServer.model.to("cpu")
    DeepHatServer.model.eval()
    print("DeepHat model loaded and ready", flush=True)

    server = ThreadingHTTPServer((args.host, args.port), DeepHatServer)
    print(f"DeepHat OpenAI-compatible server listening on http://{args.host}:{args.port}/v1", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
