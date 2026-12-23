<!-- @author kongweiguang -->

# Pinyin lookup data

Compact binary tables embedded by `../pinyin_table.rs` with `include_bytes!`, so `ghostdesk-domain` can match Chinese app names by pinyin without extra dependencies.

- Source: Python `pypinyin 0.55.0`, used once offline; not a build or runtime dependency.
- Range: `U+4E00..=U+9FFF` (20,992 slots, 20,924 with a reading, 419 toneless syllables, 6,310 extra readings).

## Format

1. `pinyin_index.bin` (41,984 bytes): little-endian `u16` per code point (`codepoint - 0x4E00`). `0` means no reading; otherwise `SYLLABLES[idx - 1]` is the most common one.
2. `pinyin_extra.bin` (25,240 bytes): little-endian `(offset: u16, syllable_idx: u16)` records sorted by `offset`, for characters with several readings.

## Regenerating

Only needed when updating the tables:

```python
# Install first: pip install --user pypinyin==0.55.0
import re
import struct
import sys
from pypinyin import Style, pinyin

BASE, END = 0x4E00, 0x9FFF
MAX_EXTRA = 3
out_dir = sys.argv[1]
is_valid = lambda s: re.fullmatch(r"[a-z]+", s) is not None

primary, extras = [], []
for cp in range(BASE, END + 1):
    ch = chr(cp)
    py = pinyin(ch, style=Style.NORMAL, heteronym=False, errors=lambda _: [""])
    s = (py[0][0] if py and py[0] else "").lower()
    s = s if is_valid(s) else ""
    primary.append(s)
    alts = []
    if s:
        hs = pinyin(ch, style=Style.NORMAL, heteronym=True, errors=lambda _: [""])
        for h in (hs[0] if hs else []):
            h = h.lower()
            if is_valid(h) and h != s and h not in alts:
                alts.append(h)
    extras.append(alts[:MAX_EXTRA])

syllables = sorted({s for s in primary if s} | {a for al in extras for a in al})
index = {s: i + 1 for i, s in enumerate(syllables)}

with open(f"{out_dir}/pinyin_index.bin", "wb") as f:
    for s in primary:
        f.write(struct.pack("<H", index.get(s, 0)))

with open(f"{out_dir}/pinyin_extra.bin", "wb") as f:
    for off, al in enumerate(extras):
        for a in al:
            f.write(struct.pack("<HH", off, index[a]))

print("syllables:", len(syllables), "covered:", sum(bool(s) for s in primary))
print(syllables)
```
