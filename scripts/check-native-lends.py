import json
import subprocess
import sys

with open(sys.argv[1]) as source:
    report = json.load(source)
if not report.get("success") or report.get("degradations"):
    raise SystemExit(f"failed to compile lends.o: {report}")

# Nothing is allocated: the code calls no function outside itself.
undefined = subprocess.check_output(["nm", "-u", sys.argv[2]], text=True)
if undefined.strip():
    raise SystemExit(f"unexpected undefined symbols in lends.o:\n{undefined}")
