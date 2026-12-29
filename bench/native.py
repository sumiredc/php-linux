"""workloads.json をコンテナの中で直接動かし、1 単位あたりの秒数を 1 行の JSON で出す。bench/run.sh が使う。

引数: workloads.json のあるディレクトリ、入力のディレクトリ
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

bench, data = sys.argv[1:]
with open(f"{bench}/workloads.json") as f:
    workloads = json.load(f)


def measure(workload):
    count = workload["native"]
    started = time.perf_counter()
    done = subprocess.run([*workload["command"], str(count)], check=True, capture_output=True)
    elapsed = time.perf_counter() - started
    return (float(done.stdout) if workload.get("self_timed") else elapsed) / count


with tempfile.TemporaryDirectory() as work:
    shutil.copytree(data, work, dirs_exist_ok=True)
    os.chdir(work)
    # 公式のイメージには .pyc がない。ゲストと条件を揃えるため、先に 1 度動かして作らせる
    for workload in workloads:
        measure({**workload, "native": 1})
    print(json.dumps([measure(workload) for workload in workloads]))
