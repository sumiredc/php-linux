"""標準入力の CSV を集計し、report.json に書く。利用者が渡しそうなスクリプトの例。"""

import collections
import csv
import datetime
import json
import re
import statistics
import sys

amounts = collections.defaultdict(list)
skipped = 0
for row in csv.DictReader(sys.stdin):
    if not re.fullmatch(r"[A-Z]{2}-\d{4}", row["code"]):
        skipped += 1
        continue
    month = datetime.date.fromisoformat(row["date"]).strftime("%Y-%m")
    amounts[month, row["code"][:2]].append(int(row["quantity"]) * float(row["price"]))

report = [
    {
        "month": month,
        "category": category,
        "count": len(values),
        "total": round(sum(values), 2),
        "median": round(statistics.median(values), 2),
    }
    for (month, category), values in sorted(amounts.items())
]
with open("report.json", "w") as f:
    json.dump({"rows": report, "skipped": skipped}, f)
print(sum(row["count"] for row in report), skipped)
