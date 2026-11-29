import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
EXAMPLE = os.path.dirname(HERE)                      # examples/q5route
TOOL = os.path.dirname(os.path.dirname(EXAMPLE))     # tools/cuda-port
for p in (TOOL, EXAMPLE):
    if p not in sys.path:
        sys.path.insert(0, p)
