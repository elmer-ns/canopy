#!/usr/bin/env python3
import json
import sys
from pathlib import Path

text = Path(sys.argv[1]).read_text(encoding="utf-8")
literal = json.dumps(text, ensure_ascii=False).replace("{", r"\{")
print(literal)
