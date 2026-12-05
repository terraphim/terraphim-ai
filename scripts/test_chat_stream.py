#!/usr/bin/env python3
"""Exercise /chat against a running Terraphim server with a real streaming provider."""

import argparse
import json
import uuid
from urllib.error import HTTPError
from urllib.request import Request, urlopen


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base_url", help="Loopback URL of the Terraphim server")
    parser.add_argument("role", help="Configured role with a streaming chat model")
    parser.add_argument("--expect-model", help="Exact provider model expected in the JSON reply")
    args = parser.parse_args()
    base = args.base_url.rstrip("/")

    def post(path, body, accept="application/json"):
        headers = {"Content-Type": "application/json", "Accept": accept}
        return urlopen(Request(base + path, json.dumps(body).encode(), headers), timeout=90)

    def completion(prompt, max_tokens, request_id=None):
        body = {"role": args.role, "messages": [{"role": "user", "content": prompt}],
                "max_tokens": max_tokens}
        if request_id:
            body["request_id"] = request_id
        return body

    def stop(key):
        with post("/chat/cancel", {"request_id": key}) as response:
            assert response.status == 204, response.status

    key = str(uuid.uuid4())
    stop(key)
    try:
        with post("/chat", completion("Count to fifty.", 96, key), "text/event-stream"):
            raise AssertionError("A cancelled request was allowed to start")
    except HTTPError as error:
        assert error.code == 409, error.code

    prompt = "Write the first thirty positive whole numbers, one per line."
    for stopping in (True, False):
        key = str(uuid.uuid4())
        deltas = []
        terminal = None
        with post("/chat", completion(prompt, 160, key), "text/event-stream") as response:
            assert response.headers.get_content_type() == "text/event-stream", response.headers
            for raw in response:
                if not raw.startswith(b"data:"):
                    continue
                event = json.loads(raw[5:])
                if event.get("done"):
                    assert terminal is None, "Two terminal events"
                    terminal = event
                elif "delta" in event:
                    assert terminal is None, "Delta after terminal"
                    deltas.append(event["delta"])
                    if stopping and len(deltas) == 2:
                        stop(key)
        assert terminal is not None and len(deltas) >= 2 and "".join(deltas).strip()
        expected = "error" if stopping else "success"
        assert terminal["status"] == expected, terminal
        if stopping:
            assert terminal["error"] == "Chat stopped", terminal
        print(f"{expected}: {len(deltas)} deltas and one terminal event")

    with post("/chat", completion("Name a colour.", 12)) as response:
        assert response.headers.get_content_type() == "application/json", response.headers
        reply = json.load(response)
        assert reply["status"] == "success" and reply["message"].strip(), reply
        if args.expect_model:
            assert reply["model_used"] == args.expect_model, reply["model_used"]
    print("Pre-cancellation and existing JSON client passed.")


if __name__ == "__main__":
    main()
