# SPDX-License-Identifier: Apache-2.0
from pathlib import Path
import sys

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from recipes.common import main

raise SystemExit(main())
