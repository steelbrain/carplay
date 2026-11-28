#!/usr/bin/env python3
"""Checks which MFi identity release files embed.

    check-identity.py --development FILE...
    check-identity.py --supplied IDENTITY_DIR FILE...

A FILE ending in .apk is checked through the libcarplay_android.so of each ABI, which must
all be in it; any other FILE (a Linux release binary) is checked as it is.

carplay-mfi's build script copies the identity's certificate.p7b and identity.pk8 into the
program byte for byte (include_bytes!), so a file's bytes are in the program exactly when
the build embedded it.

--development: each program embeds the public development identity (identities/dev-identity/).
--supplied:    no program holds the development identity's files or its certificate's
               subject (CN=IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED), and each embeds the
               certificate in IDENTITY_DIR.

Prints only the programs' names and the verdicts, nothing about the identities.
"""

import argparse
import pathlib
import sys
import zipfile

ABIS = ("arm64-v8a", "armeabi-v7a", "x86_64")
REPO = pathlib.Path(__file__).resolve().parents[2]
DEVELOPMENT = REPO / "identities" / "dev-identity"
# The development certificate's common name; no code outside tests spells it out.
DEVELOPMENT_NAME = b"IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED"


def programs(path):
    """(name, bytes or None) for each program in the file; None when it is missing."""
    if path.suffix != ".apk":
        yield str(path), path.read_bytes()
        return
    with zipfile.ZipFile(path) as apk:
        for abi in ABIS:
            name = f"lib/{abi}/libcarplay_android.so"
            try:
                yield f"{path}!{name}", apk.read(name)
            except KeyError:
                yield f"{path}!{name}", None


def verdict(program, development, supplied):
    """(ok, text) for one program."""
    has_development = [part in program for part in development]
    if supplied is None:
        if all(has_development):
            return True, "embeds the development identity"
        return False, "does not embed the development identity"
    if any(has_development):
        return False, "embeds (part of) the development identity"
    if supplied not in program:
        return False, "does not embed the supplied certificate"
    return True, "embeds the supplied identity, not the development one"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--development", action="store_true")
    mode.add_argument("--supplied", type=pathlib.Path, metavar="IDENTITY_DIR")
    parser.add_argument("files", type=pathlib.Path, nargs="+", metavar="FILE")
    args = parser.parse_args()

    development = [
        (DEVELOPMENT / name).read_bytes() for name in ("certificate.p7b", "identity.pk8")
    ]
    if DEVELOPMENT_NAME not in development[0]:
        print("error: the development certificate's subject has changed", file=sys.stderr)
        return 1
    development.append(DEVELOPMENT_NAME)
    supplied = None
    if args.supplied is not None:
        supplied = (args.supplied / "certificate.p7b").read_bytes()
        if supplied == development[0]:
            print("error: the supplied certificate is the development one", file=sys.stderr)
            return 1

    failed = False
    for path in args.files:
        for name, program in programs(path):
            if program is None:
                ok, text = False, "is missing"
            else:
                ok, text = verdict(program, development, supplied)
            if ok:
                print(f"{name}: {text}")
            else:
                print(f"error: {name}: {text}", file=sys.stderr)
                failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
