#!/usr/bin/env python3
"""The smallest useful front end for betterTunes: pick a device, see what a
sync would do, and sync, answering questions on the way. Only Python's
standard library. docs/FRONTENDS.md describes the messages.

    python3 examples/frontend.py [path to bt]
"""
import json
import subprocess
import sys


class BT:
    def __init__(self, bt="bt"):
        self.process = subprocess.Popen(
            [bt, "serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8"
        )
        self.last_id = 0
        self.events = []  # those that came while waiting for an answer

    def read(self):
        line = self.process.stdout.readline()
        if not line:
            sys.exit("bt ended")
        return json.loads(line)

    def call(self, method, **params):
        self.last_id += 1
        message = {"jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params}
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()
        while True:
            message = self.read()
            if message.get("id") != self.last_id:
                self.events.append(message)
            elif "error" in message:
                raise RuntimeError(message["error"]["message"])
            else:
                return message["result"]

    def run(self, args, devices):
        """Runs a bt command to its end; returns whether it went well."""
        job = self.call("job.start", args=args, devices=devices)["job"]
        while True:
            event = self.events.pop(0) if self.events else self.read()
            name, p = event.get("method"), event.get("params", {})
            if p.get("job") != job:
                continue
            if name in ("job.output", "job.message"):
                print(p["text"])
            elif name == "job.progress" and p["state"] == "step":
                print(p["label"] + "...")
            elif name == "job.progress" and p["state"] == "update":
                print(f"\r{p['label']} {p['done']}/{p['total']} ", end="", flush=True)
            elif name == "job.progress":
                print()
            elif name == "job.question":
                self.call("job.answer", job=job, question=p["question"], answer=ask(p))
            elif name == "job.finished":
                return p["ok"]


def ask(q):
    """None means no answer; bt then does the safe thing."""
    print(q["prompt"])
    if q["kind"] == "confirm":
        text = input("[Y/n] " if q["default"] else "[y/N] ").strip().lower()
        return q["default"] if not text else text.startswith("y")
    if q["kind"] == "text":
        return input("> ") or None
    if q["kind"] == "password":
        import getpass
        return getpass.getpass()
    for i, item in enumerate(q["items"]):
        print(f"{i:4}  {item}")
    text = input("numbers, or Enter for none: " if q["kind"] == "choose_many" else "number: ").split()
    try:
        numbers = [int(t) for t in text]
    except ValueError:
        return None
    if q["kind"] == "choose_many":
        return numbers
    return numbers[0] if numbers else None


def main():
    bt = BT(sys.argv[1] if len(sys.argv) > 1 else "bt")
    if bt.call("server.info")["protocol"] != 1:
        sys.exit("this bt is too new for this program")
    devices = [d for d in bt.call("devices.list")["devices"] if d["paired"]]
    if not devices:
        sys.exit("No devices found.")
    for i, d in enumerate(devices):
        print(f"{i}  {d.get('name', '?')} ({d.get('model', '?')})")
    device = devices[int(input("Which one? ") or 0)]["id"]
    plan = bt.call("plan.get", device=device)
    print(f"{plan['selection_text']}: {plan['songs']} songs, {plan['bytes'] / 1e6:.0f} MB")
    if plan.get("fits") is False:
        sys.exit("That doesn't fit.")
    if input("Sync? [y/N] ").lower().startswith("y"):
        sys.exit(0 if bt.run(["sync", "--device", device, "run"], [device]) else 1)


if __name__ == "__main__":
    main()
