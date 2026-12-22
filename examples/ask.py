"""Send exactly one synthetic prompt through a running local rr gateway."""

import http.client
import json
import os
import sys


def main():
    key = os.environ.get("RR_CLIENT_KEY")
    model = os.environ.get("RR_MODEL")
    if not key or not model:
        sys.exit("Set RR_CLIENT_KEY and RR_MODEL in the client environment.")

    body = {
        "model": f"openrouter/{model}",
        "messages": [{"role": "user", "content": "What is 18 plus 24? Reply in digits."}],
        "max_tokens": 32,
        "stream": False,
        "provider": {
            "allow_fallbacks": False,
            "max_price": {"prompt": 0, "completion": 0, "request": 0},
        },
        "usage": {"include": True},
    }
    headers = {"Authorization": f"Bearer {key}", "Content-Type": "application/json"}
    try:
        port = int(os.environ.get("RR_PORT", "20138"))
        client = http.client.HTTPConnection("127.0.0.1", port, timeout=75)
        try:
            client.request("POST", "/v1/chat/completions", json.dumps(body), headers)
            response = client.getresponse()
            if response.status != 200 or response.getheader("x-hk-stage") != "settled":
                sys.exit(f"HTTP {response.status}. Check the ledger before retrying.")
            answer = json.load(response)
        finally:
            client.close()
        # Keep terminal control characters in model output escaped.
        print(json.dumps(answer["choices"][0]["message"]["content"]))
    except (OSError, http.client.HTTPException, ValueError, OverflowError, KeyError, IndexError, TypeError):
        sys.exit("No usable reply. Check the ledger before retrying.")


if __name__ == "__main__":
    main()
