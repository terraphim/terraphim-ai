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
    parser.add_argument("--role-search", help="Term present in this disposable role's indexed Markdown")
    parser.add_argument("--record-search", help="Write the live contract events as JSON Lines")
    parser.add_argument("--record-usage", help="Verify provider-measured usage and save the actual events as a JSON array")
    args = parser.parse_args()
    if args.record_search and not args.role_search:
        parser.error("--record-search needs --role-search")
    base = args.base_url.rstrip("/")

    def post(path, body, accept="application/json"):
        headers = {"Content-Type": "application/json", "Accept": accept}
        return urlopen(Request(base + path, json.dumps(body).encode(), headers), timeout=90)

    def completion(prompt, max_tokens, request_id=None):
        body = {"role": args.role, "messages": [{"role": "user", "content": prompt}],
                "max_tokens": max_tokens, "temperature": 0.0}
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
    if args.record_usage:
        for cancelling in (True, False):
            key = str(uuid.uuid4())
            request = completion(prompt if cancelling else "Write only the word release.", 160 if cancelling else 10, key)
            frames = []
            with post("/chat", {**request, "include_stream_usage": True}, "text/event-stream") as response:
                for raw in response:
                    if not raw.startswith(b"data:"):
                        continue
                    frame = json.loads(raw[5:])
                    frames.append(frame)
                    if cancelling and len(frames) == 2:
                        assert frame["event"]["type"] == "message_delta"
                        stop(key)
            if cancelling:
                assert frames[-1] == {"status": "error", "done": True, "error": "Chat stopped"}
                assert not any(f.get("event", {}).get("type") == "usage_update" for f in frames)
                continue
            assert frames[-1]["done"] and frames[-1]["status"] == "success"
            events = [f["event"] for f in frames]
            start, *deltas, usage, end = events
            assert start["type"] == "message_start" and start["role"] == "assistant"
            assert deltas and all(d["type"] == "message_delta" and d["id"] == start["id"] for d in deltas)
            assert end == {"type": "message_end", "id": start["id"]}
            assert usage["type"] == "usage_update" and all(
                type(usage[k]) is int and usage[k] > 0 for k in ("input_tokens", "output_tokens"))
            with open(args.record_usage, "w", encoding="utf-8") as output:
                json.dump(events, output, ensure_ascii=False, indent=2)
                output.write("\n")
            print(f"Real provider reported {usage['input_tokens']} input and {usage['output_tokens']} output tokens.")

    if args.role_search:
        with post("/documents/search", {"role": args.role, "search_term": args.role_search, "limit": 5}) as response:
            titles = [row["title"][:160] for row in json.load(response)["results"]][:5]
        assert titles, "Index at least one matching Markdown document in the disposable role"
        request = completion("Summarise the attached search results in one sentence.", 80, str(uuid.uuid4()))
        request["role_search_query"] = args.role_search
        with post("/chat", request, "text/event-stream") as response:
            frames = [json.loads(line[5:]) for line in response if line.startswith(b"data:")]
        assert frames[-1].get("status") == "success" and frames[-1].get("done") is True, frames[-1]
        events = [frame["event"] for frame in frames]
        start, requested, running, done, *replies, end = events
        assert start["type"] == "message_start" and start["role"] == "assistant"
        assert requested["type"] == "tool_call_requested" and args.role in requested["title"]
        assert running == {"type": "tool_call_running", "id": requested["id"]}
        assert done == {"type": "tool_call_done", "id": requested["id"], "output": "\n".join(titles)}
        assert replies and all(delta["type"] == "message_delta" and delta["id"] == start["id"] for delta in replies)
        assert "".join(delta["text"] for delta in replies).strip()
        assert end == {"type": "message_end", "id": start["id"]}
        with post("/conversations", {"role": args.role, "title": "Disposable role search trace"}) as response:
            conversation = json.load(response)["conversation_id"]
        trace = [requested, running, done]
        answer = "".join(delta["text"] for delta in replies)
        with post(f"/conversations/{conversation}/messages",
                  {"role": "assistant", "content": answer, "role_search_trace": trace}) as response:
            assert json.load(response)["message_id"]
        with urlopen(f"{base}/conversations/{conversation}", timeout=10) as response:
            message, = json.load(response)["conversation"]["messages"]
            context, = message["context_items"]
            assert context["metadata"]["format"] == "terraphim.role-search-trace.v1"
            assert message["content"] == answer and json.loads(context["content"]) == trace
        for incorrect_role, incorrect_trace in (("user", trace), ("assistant", [requested, done])):
            try:
                with post(f"/conversations/{conversation}/messages",
                          {"role": incorrect_role, "content": "Invalid trace", "role_search_trace": incorrect_trace}):
                    raise AssertionError("Accepted invalid message trace")
            except HTTPError as error:
                assert error.code == 400, error.code
        if args.record_search:
            with open(args.record_search, "x", encoding="utf-8") as recording:
                for event in events:
                    recording.write(json.dumps(event, ensure_ascii=False) + "\n")
        print(f"Real role search returned {len(titles)} indexed documents and {len(replies)} provider deltas.")
        for invalid in ("", "x" * 513):
            try:
                with post("/chat", {**request, "role_search_query": invalid}, "text/event-stream"):
                    raise AssertionError("Accepted an invalid role search")
            except HTTPError as error:
                assert error.code == 422, error.code
    print("Pre-cancellation and existing JSON client passed.")


if __name__ == "__main__":
    main()
