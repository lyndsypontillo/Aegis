#!/usr/bin/env python3
import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class DeepHatServer(BaseHTTPRequestHandler):
    model = None
    tokenizer = None
    model_name = "DeepHat-V1-7B"

    def do_GET(self):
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

        length = int(self.headers.get("content-length", "0"))
        payload = json.loads(self.rfile.read(length))
        messages = payload.get("messages", [])
        prompt = self.tokenizer.apply_chat_template(
            messages,
            tokenize=False,
            add_generation_prompt=True,
        )
        inputs = self.tokenizer(prompt, return_tensors="pt").to(self.model.device)
        output = self.model.generate(
            **inputs,
            max_new_tokens=int(payload.get("max_tokens", 768)),
            do_sample=float(payload.get("temperature", 0.1)) > 0,
            temperature=float(payload.get("temperature", 0.1)),
            pad_token_id=self.tokenizer.eos_token_id,
        )
        generated = output[0][inputs["input_ids"].shape[-1] :]
        content = self.tokenizer.decode(generated, skip_special_tokens=True).strip()
        self.respond(
            {
                "object": "chat.completion",
                "model": payload.get("model", self.model_name),
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
            }
        )

    def respond(self, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model-path", default="models/DeepHat-V1-7B")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8000)
    args = parser.parse_args()

    try:
        import torch
        from transformers import AutoModelForCausalLM, AutoTokenizer
    except ImportError as error:
        raise SystemExit(
            "Missing Python inference dependencies. Install torch and transformers, "
            "or run another OpenAI-compatible local server and set AEGIS_LLM_BASE_URL."
        ) from error

    dtype = torch.float16 if torch.cuda.is_available() else torch.float32
    DeepHatServer.tokenizer = AutoTokenizer.from_pretrained(args.model_path, trust_remote_code=True)
    DeepHatServer.model = AutoModelForCausalLM.from_pretrained(
        args.model_path,
        torch_dtype=dtype,
        device_map="auto" if torch.cuda.is_available() else None,
        trust_remote_code=True,
    )
    DeepHatServer.model.eval()

    server = ThreadingHTTPServer((args.host, args.port), DeepHatServer)
    print(f"DeepHat OpenAI-compatible server listening on http://{args.host}:{args.port}/v1", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
