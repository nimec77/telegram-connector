#!/usr/bin/env python3
"""Summarize a finite window of connector timing lines on stdin. Never echo input."""

from collections import Counter
import json
from math import ceil
from statistics import median
import sys


SOURCES = {"live", "unattributed", "common_difference", "channel_difference"}
STAGES = (
    ("post_to_socket", "posted_to_socket_ms", 1),
    ("post_to_dequeue", "posted_to_dequeue_ms", 1),
    ("socket_to_dequeue", "socket_to_dequeue_us", 1000),
    ("dequeue_to_append", "dequeue_to_append_us", 1000),
    ("append_to_insert", "append_to_insert_us", 1000),
    ("insert_to_commit", "insert_to_commit_us", 1000),
)


def distribution(values):
    if not values:
        return {"n": 0}
    values.sort()
    return {"n": len(values), "median": round(median(values), 4),
            "p95": values[ceil(.95 * len(values)) - 1], "max": values[-1]}


def summarize(lines):
    sources = Counter()
    samples = {name: [] for name, _, _ in STAGES}
    negative = drops = count = 0
    for line in lines:
        if "group_capture_timing" not in line:
            continue
        row = json.loads(line)
        if isinstance(row, dict) and "MESSAGE" in row:
            row = json.loads(row["MESSAGE"])
        if not isinstance(row, dict) or row.get("event") != "group_capture_timing":
            continue
        source = row["source"]
        count += 1
        if source not in SOURCES or count > 200_000:
            raise ValueError
        sources[source] += 1
        lost = row["dropped_before"]
        if type(lost) is not int or lost < 0:
            raise ValueError
        drops += lost
        if source != "live":
            continue
        if row["recovering"] or (row["posted_to_socket_ms"] is None) != (row["socket_to_dequeue_us"] is None):
            raise ValueError
        for stage, field, scale in STAGES:
            value = row[field]
            if value is None and field in ("posted_to_socket_ms", "socket_to_dequeue_us"):
                continue
            if type(value) is not int or (value < 0 and scale != 1):
                raise ValueError
            samples[stage].append(value / scale)
        # Preserve negative values in the distributions to expose possible clock skew.
        negative += (row["posted_to_socket_ms"] if row["posted_to_socket_ms"] is not None
                     else row["posted_to_dequeue_ms"]) < 0
    if not count:
        raise ValueError
    return {"sources": dict(sources), "live": sources["live"],
            "socket_samples": len(samples["post_to_socket"]),
            "reported_drops": drops, "negative_post_age": negative,
            "live_ms": {name: distribution(values) for name, values in samples.items()}}


if __name__ == "__main__":
    try:
        print(json.dumps(summarize(sys.stdin), indent=2))
    except (ValueError, TypeError, KeyError, RecursionError, OverflowError, OSError):
        sys.exit("No usable timing window. Check JSON, stage values and the 200,000-record limit.")
