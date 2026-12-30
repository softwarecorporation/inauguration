#!/usr/bin/env python3
"""Optional Cortex-M33 checked array-index effects and current-function failure return regression; no compiler build."""

from thumb_fixture import run_suite

if __name__ == "__main__":
    run_suite("index", "ThumbIndex", "index", __doc__,
              "valid/boundary/negative indices, effects, optimizer exits")
