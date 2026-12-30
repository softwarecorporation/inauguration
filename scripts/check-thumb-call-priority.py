#!/usr/bin/env python3
"""Optional Cortex-M33 declared-call priority and MMIO control regression; no compiler build."""

from thumb_fixture import run_suite

if __name__ == "__main__":
    run_suite("call-priority", "ThumbCallPriority", "call priority", __doc__,
              "declared overrides and MMIO controls")
