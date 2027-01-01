#!/usr/bin/env python3
"""Optional Cortex-M33 signed division/remainder and current-function zero-divisor return regression; no compiler build."""

from thumb_fixture import run_suite

if __name__ == "__main__":
    run_suite("division", "ThumbDivision", "division", __doc__,
              "signed values, zero returns, effects, stack arguments")
