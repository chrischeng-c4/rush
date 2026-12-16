"""Validate a completed 022 CSV against the selected command matrix.

Only synthetic command labels already present in the matrix are accepted.
No installed Rush, credentials, service or upstream CLIs are needed.
"""
from collections import defaultdict
import csv
import math
import statistics


def report(path, header, labels):
    groups = defaultdict(list)
    expected = set(labels)
    if not expected or len(labels) != len(expected):
        raise ValueError("expected a nonempty set of distinct successful commands")
    with path.open(encoding="utf-8", newline="") as stream:
        reader = csv.DictReader(stream)
        if reader.fieldnames != header:
            raise ValueError("unexpected CSV columns")
        settings = None
        for i, row in enumerate(reader, 2):
            label = row["command"]
            if label not in expected or None in row or None in row.values():
                raise ValueError(f"line {i}: unexpected or repeated command, or incorrect column count")
            expected.remove(label)
            pairs, workers = int(row["pairs"]), int(row["workers"])
            if pairs < 1 or not 0 <= workers <= 64 or settings not in (None, (pairs, workers)):
                raise ValueError(f"line {i}: inconsistent sample counts")
            settings = pairs, workers
            values = {}
            for field in header[3:]:
                if not workers and field.endswith("_calls_per_second"):
                    if row[field]:
                        raise ValueError(f"line {i}: unexpected throughput data")
                    continue
                value = float(row[field])
                if not math.isfinite(value) or value < 0 or (not value and field != "daemon_cpu_mean_ms"):
                    raise ValueError(f"line {i}: invalid {field}")
                if "_p95_" in field and value < values[field.replace("_p95_", "_p50_")]:
                    raise ValueError(f"line {i}: P95 smaller than P50")
                values[field] = value
            groups[label.split()[0]].append(values)
    if expected:
        raise ValueError(f"incomplete CSV, {len(expected)} missing commands")
    print(f"{len(labels)} successful forms, {pairs} timed pairs per form, {workers} workers")
    print("Median ratios per form (time = original / Rush, throughput = Rush / original)")
    print("CLI        forms  wall-P50  wall-P95  CPU-P50  CPU-P95  throughput  max-daemon-MiB")
    for name, rows in sorted(groups.items()):
        def ratio(field, first="original", second="rush"):
            return statistics.median(r[first + "_" + field] / r[second + "_" + field] for r in rows)
        rates = f"{ratio('calls_per_second', 'rush', 'original'):.2f}" if workers else "-"
        peak = max(r["daemon_sample_rss_mib"] for r in rows)
        print(f"{name:10s} {len(rows):5} {ratio('wall_p50_ms'):9.2f} {ratio('wall_p95_ms'):9.2f}"
              f" {ratio('cpu_p50_ms'):8.2f} {ratio('cpu_p95_ms'):8.2f} {rates:>11} {peak:15.2f}")
    return 0
