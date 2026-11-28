#!/bin/bash
# Makes the Chinese and Japanese fonts the home screen embeds (theme.rs): Noto Sans CJK SC
# and JP, Regular and Bold (SIL Open Font License 1.1, NotoSansCJK-OFL.txt), from Debian's
# fonts-noto-cjk, cut down to the characters of the zh-Hans and ja catalogs
# (../locales/zh-Hans.toml, ../locales/ja.toml), each language's own name, digits and
# punctuation. IBM Plex Sans draws Latin and Cyrillic text, so no other language needs a
# font of its own.
#
# Run it again whenever those catalogs change: `cargo test -p carplay-ui` fails while a
# catalog uses a character its font lacks. It needs Debian (or Ubuntu) with fonts-noto-cjk
# and python3-fonttools; --install installs them first, as root. On a Mac, in the Linux
# test container from the workspace root:
#
#   /tmp/cp-linux-test/linux-check.sh . bash crates/carplay-ui/assets/subset-fonts.sh --install
#
# Bold stands in for IBM Plex Sans SemiBold (weight 600), as CSS picks it: Noto Sans CJK
# has no 600, and for a missing weight above 500 the next heavier one comes first.
set -euo pipefail
cd "$(dirname "$0")"

if [ "${1:-}" = --install ]; then
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        fonts-noto-cjk python3-fonttools >/dev/null
fi

noto=/usr/share/fonts/opentype/noto
for file in NotoSansCJK-Regular.ttc NotoSansCJK-Bold.ttc; do
    [ -f "$noto/$file" ] || { echo "$noto/$file is missing: install fonts-noto-cjk" >&2; exit 1; }
done
python3 -I -c 'import fontTools.subset' 2>/dev/null ||
    { echo "fontTools is missing: install python3-fonttools" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Every character of a catalog's messages, the language's own name, ASCII digits and
# punctuation, and the punctuation Chinese and Japanese text uses.
characters() {
    python3 -I - "$1" "$2" <<'EOF'
import string
import sys
import tomllib

with open(sys.argv[1], "rb") as f:
    catalog = tomllib.load(f)

def texts(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from texts(item)

chars = set()
for key, value in catalog.items():
    if key != "same-as-english":
        for text in texts(value):
            chars.update(text)
chars.update(sys.argv[2])
chars.update(string.digits + string.punctuation)
chars.update("、。，．：；！？「」『』（）〈〉《》【】〔〕・ー～…‥　")
chars.discard("\n")
print("".join(sorted(chars)))
EOF
}

characters ../locales/zh-Hans.toml "简体中文" > "$work/zh.txt"
characters ../locales/ja.toml "日本語" > "$work/ja.txt"

# Debian's collections hold the faces in this order: 0 JP, 1 KR, 2 SC, 3 TC, 4 HK.
subset() { # collection, face, characters, output
    python3 -I -m fontTools.subset "$noto/$1" --font-number="$2" --text-file="$work/$3" --output-file="$4" \
        --layout-features-='vert,vrt2,vkna,vkrn,vpal,valt,vhal,vchw' \
        --name-IDs='*' --no-hinting
    echo "$4: $(wc -c < "$4") bytes"
}
subset NotoSansCJK-Regular.ttc 2 zh.txt NotoSansSC-Regular.otf
subset NotoSansCJK-Bold.ttc 2 zh.txt NotoSansSC-Bold.otf
subset NotoSansCJK-Regular.ttc 0 ja.txt NotoSansJP-Regular.otf
subset NotoSansCJK-Bold.ttc 0 ja.txt NotoSansJP-Bold.otf
dpkg-query -W -f='from ${Package} ${Version}\n' fonts-noto-cjk 2>/dev/null || true
