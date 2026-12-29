"""Read-only MCP search benchmark; prints counts/timings, never source contents.

Example: python scripts/benchmark-mcp-search.py --executable target/debug/winfinder-mcp.exe --query "A3" --kind files --repeat 10 --concurrency 4
"""
import argparse
import concurrent.futures
import json
import math
import os
import queue
import subprocess
import threading
import time


def peak_memory(process):
    if os.name != "nt":
        return None
    import ctypes
    from ctypes import wintypes

    class Counters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
            (name, ctypes.c_size_t) for name in
            ("peak_working_set", "working_set", "peak_paged_pool", "paged_pool",
             "peak_nonpaged_pool", "nonpaged_pool", "pagefile", "peak_pagefile")]

    counters = Counters()
    counters.cb = ctypes.sizeof(counters)
    if ctypes.windll.psapi.GetProcessMemoryInfo(
            ctypes.c_void_p(int(process._handle)), ctypes.byref(counters), counters.cb):
        return counters.peak_working_set
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--executable", required=True)
    parser.add_argument("--state-file")
    parser.add_argument("--index-dir")
    parser.add_argument("--query", required=True)
    parser.add_argument("--kind", default="files")
    parser.add_argument("--repeat", type=int, default=10)
    parser.add_argument("--concurrency", type=int, default=1)
    args = parser.parse_args()
    if args.repeat < 1 or not 1 <= args.concurrency <= 4:
        parser.error("repeat must be positive; concurrency must be 1..4")
    command = [args.executable]
    for flag in ("state-file", "index-dir"):
        value = getattr(args, flag.replace("-", "_"))
        if value:
            command += ["--" + flag, value]
    process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               text=True, encoding="utf-8")
    pending, lock = {}, threading.Lock()

    def receive():
        for line in process.stdout:
            result = json.loads(line)
            with lock:
                target = pending.get(result.get("id"))
            if target:
                target.put(result)

    threading.Thread(target=receive, daemon=True).start()

    def send(message):
        process.stdin.write(json.dumps(message, ensure_ascii=False) + "\n")
        process.stdin.flush()

    def call(identifier, method, params):
        response = queue.Queue()
        with lock:
            pending[identifier] = response
            send({"jsonrpc": "2.0", "id": identifier, "method": method, "params": params})
        started = time.perf_counter()
        try:
            result = response.get(timeout=45)
        finally:
            with lock:
                pending.pop(identifier, None)
        elapsed = (time.perf_counter() - started) * 1000
        if "error" in result or result.get("result", {}).get("isError"):
            raise RuntimeError(result)
        return elapsed, result["result"]

    try:
        call(0, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                              "clientInfo": {"name": "search-benchmark", "version": "1"}})
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        params = {"name": "search", "arguments": {"query": args.query, "kind": args.kind, "limit": 10}}
        cold_ms, _ = call(1, "tools/call", params)
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as pool:
            samples = list(pool.map(lambda n: call(n + 2, "tools/call", params), range(args.repeat)))
        latencies = sorted(ms for ms, _ in samples)
        results = [r.get("structuredContent", {}) for _, r in samples]
        print(json.dumps({"query": args.query, "kind": args.kind, "concurrency": args.concurrency,
                          "samples": args.repeat, "cold_ms": round(cold_ms, 2),
                          "peak_working_set_bytes": peak_memory(process),
                          "p50_ms": round(latencies[math.ceil(len(latencies) * .50) - 1], 2),
                          "p95_ms": round(latencies[math.ceil(len(latencies) * .95) - 1], 2),
                          "candidate_counts": sorted({r.get("candidate_count", 0) for r in results}),
                          "last_server_timings_ms": results[-1].get("timings_ms"),
                          "expanded": any(r.get("expanded", False) for r in results),
                          "truncated": any(r.get("truncated", False) for r in results)}, ensure_ascii=False))
    finally:
        process.stdin.close()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


if __name__ == "__main__":
    main()
