#!/usr/bin/env python3
"""The manifest of a release: what the programs read to tell of a newer version.

  .github/scripts/manifest.py compose DIR VERSION [NOTES]

writes DIR/manifest.json for the release VERSION: its notes in English and in Ukrainian, from
NOTES (release-notes.md of the repository unless another file is given), and every archive and
installer that DIR/SHA256SUMS names, each with its size in DIR, its SHA256 there, and what it is.
The sources of the libraries, which SHA256SUMS names too, are no program's file and are left out.
Where a file is fetched from is not written: the programs build that from the file's name
(crates/fts-core/src/release.rs, which reads the manifest and says what it may hold). A version
before its release, 0.2.0-rc.1, has its manifest like any other: the programs take it for no
release and tell of none.

  .github/scripts/manifest.py check DIR VERSION

holds DIR/manifest.json to be that: of VERSION, with notes in both languages, naming the twelve
archives and the two installers of a release and nothing else, each with the sum SHA256SUMS gives
it, which is the file's own, and with the file's own size; and short enough for the programs.

  .github/scripts/manifest.py selftest [--write]

is what every push checks. A release of made-up files is composed, and is byte for byte
crates/fts-core/testdata/release-manifest.json, the manifest the programs' reader is tested on
(`--write` writes that file anew, after a change here); `check` passes it, and refuses it with a
file left out, one added, another sum, another size or another version; and release-notes.md has
the notes of the version in Cargo.toml.

release-notes.md is what the operators read under "a newer version is out", as plain text:

  # 0.2.0

  ## English

  What is new, in a few lines.

  ## Українська

  Що нового, кількома рядками.
"""

import hashlib
import json
import pathlib
import re
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
NOTES = ROOT / "release-notes.md"
SAMPLE = ROOT / "crates" / "fts-core" / "testdata" / "release-manifest.json"
# The programs read 256 KiB of a manifest (`LIMIT` of release.rs), those already given out too:
# a longer one would tell them of no release at all.
LIMIT = 64 << 10
# And leave out a file of more than 256 MiB (`FILE_LIMIT` there), which none is near.
FILE_LIMIT = 256 << 20
# The notes of one language, in characters: a few lines, not a history.
NOTES_LIMIT = 4000
LANGUAGES = {"English": "en", "Українська": "uk"}
ARCHIVE = re.compile(r"ft-station-(web|desktop)-(linux|windows|macos)-(x86_64|aarch64)\.(tar\.gz|zip)")
INSTALLER = re.compile(r"ft-station-windows-(x86_64|aarch64)-setup\.exe")
# What a release gives the programs: package.sh's archives of the six targets, and the installers.
RELEASE = [
    *(
        f"ft-station-{build}-{system}-{arch}.{'tar.gz' if system == 'linux' else 'zip'}"
        for system in ("linux", "windows", "macos")
        for arch in ("x86_64", "aarch64")
        for build in ("web", "desktop")
    ),
    *(f"ft-station-windows-{arch}-setup.exe" for arch in ("x86_64", "aarch64")),
]


class Wrong(Exception):
    """The release, its notes or its manifest is not what this script takes."""


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def notes(text, version):
    """The notes of `version` in `text`, by language: `{"en": ..., "uk": ...}`."""
    lines = text.splitlines()
    if not lines or lines[0] != f"# {version}":
        raise Wrong(f"the notes begin with {lines[0] if lines else ''!r}, not with '# {version}'")
    found, language = {}, None
    for line in lines[1:]:
        if line.startswith("## "):
            language = LANGUAGES.get(line[3:].strip())
            if language is None or language in found:
                raise Wrong(f"the notes have {line!r}: a heading is one of {', '.join(LANGUAGES)}, each once")
            found[language] = []
        elif language is not None:
            found[language].append(line)
        elif line.strip():
            raise Wrong(f"the notes have {line!r} before a language's heading")
    said = {language: "\n".join(lines).strip() for language, lines in found.items()}
    for name, language in LANGUAGES.items():
        if not said.get(language):
            raise Wrong(f"the notes say nothing under '## {name}'")
        if len(said[language]) > NOTES_LIMIT:
            raise Wrong(f"the notes under '## {name}' are longer than {NOTES_LIMIT} characters")
    return {language: said[language] for language in LANGUAGES.values()}


def listed(folder):
    """The files DIR/SHA256SUMS names, each with its sum, as `sha256sum` writes them."""
    sums = {}
    for line in (folder / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        row = re.fullmatch(r"([0-9a-f]{64}) [ *](\S+)", line)
        if not row or row[2] in sums:
            raise Wrong(f"SHA256SUMS has the line {line!r}")
        sums[row[2]] = row[1]
    return sums


def entry(name, size, sha256_of_it):
    """What the manifest says of the file `name`; nothing for one that is no program's."""
    if found := ARCHIVE.fullmatch(name):
        what = {"kind": "archive", "build": found[1], "os": found[2], "arch": found[3]}
    elif found := INSTALLER.fullmatch(name):
        what = {"kind": "installer", "os": "windows", "arch": found[1]}
    else:
        return None
    return {"file": name, **what, "size": size, "sha256": sha256_of_it}


def compose(folder, version, notes_text):
    """The manifest of the release `version` whose files and SHA256SUMS are in `folder`, as the
    bytes of manifest.json."""
    if not re.fullmatch(r"(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}(-[0-9A-Za-z.]+)?", version):
        raise Wrong(f"the version {version!r} is not three numbers, alone or with -rc.1 and the like")
    files = []
    for name, sha256_of_it in listed(folder).items():
        if said := entry(name, (folder / name).stat().st_size, sha256_of_it):
            files.append(said)
    manifest = {"version": version, "notes": notes(notes_text, version), "files": files}
    return (json.dumps(manifest, ensure_ascii=False, indent=2) + "\n").encode()


def faults(folder, version, file_limit=FILE_LIMIT):
    """What is wrong with `folder`/manifest.json as the manifest of the release `version` whose
    files are beside it, in words; nothing when it is that manifest."""
    try:
        data = (folder / "manifest.json").read_bytes()
        manifest = json.loads(data)
        sums = listed(folder)
    except (OSError, ValueError, Wrong) as e:
        return [str(e)]
    if not isinstance(manifest, dict) or not isinstance(manifest.get("files"), list):
        return ["manifest.json is not a manifest"]
    said = []
    if len(data) > LIMIT:
        said.append(f"manifest.json is {len(data)} bytes, more than the {LIMIT} kept for it")
    if set(manifest) != {"version", "notes", "files"}:
        said.append(f"manifest.json has {', '.join(manifest)}: not a version, notes and files alone")
    if manifest.get("version") != version:
        said.append(f"manifest.json is of the version {manifest.get('version')!r}, not {version}")
    told = manifest.get("notes")
    if not isinstance(told, dict) or set(told) != set(LANGUAGES.values()):
        said.append(f"manifest.json has not notes in {' and '.join(LANGUAGES.values())} alone")
    elif not all(isinstance(text, str) and text.strip() for text in told.values()):
        said.append("manifest.json has notes that say nothing")
    # What is published for the programs, and what the manifest names: the same files, once each.
    published = sorted(name for name in sums if name.startswith("ft-station-"))
    if published != sorted(RELEASE):
        said.append(f"SHA256SUMS names {', '.join(published)}: not the files of a release")
    named = [str(f.get("file") if isinstance(f, dict) else f) for f in manifest["files"]]
    if sorted(named) != sorted(RELEASE):
        said.append(f"manifest.json names {', '.join(named)}: not each file of a release once")
    for said_of_it, name in zip(manifest["files"], named):
        if name not in sums or not (folder / name).is_file():
            said.append(f"{name} is not in {folder} with its sum in SHA256SUMS")
            continue
        own = (folder / name).read_bytes()
        if sums[name] != sha256(own):
            said.append(f"{name}: SHA256SUMS has not the file's own sum")
        if not 0 < len(own) <= file_limit:
            said.append(f"{name} is {len(own)} bytes: the programs take a file of 1 to {file_limit}")
        if said_of_it != (it_is := entry(name, len(own), sha256(own))):
            said.append(f"{name}: manifest.json says {said_of_it}, the file is {it_is}")
    return said


def cargo_version():
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    package = re.search(r"^\[workspace\.package\]$(.*?)^\[", cargo, re.M | re.S)
    version = package and re.search(r'^version = "(.*)"$', package[1], re.M)
    if not version:
        raise Wrong("Cargo.toml has no version")
    return version[1]


def made_up(folder):
    """A release of made-up files in `folder`, with its SHA256SUMS: the programs' fourteen and the
    two sources that go with them. Its notes."""
    names = [*RELEASE, "hamlib-4.7.1.tar.gz", "libusb-1.0.24.tar.bz2"]
    sums = []
    for n, name in enumerate(names):
        data = f"{name}\n".encode() * (n + 1)
        (folder / name).write_bytes(data)
        sums.append(f"{sha256(data)}  {name}\n")
    (folder / "SHA256SUMS").write_text("".join(sums), encoding="utf-8")
    return "# 1.2.3\n\n## English\n\nWhat is new.\nIn two lines.\n\n## Українська\n\nЩо нового.\n"


def selftest(write):
    with tempfile.TemporaryDirectory() as temporary:
        folder = pathlib.Path(temporary)
        composed = compose(folder, "1.2.3", made_up(folder))
        if write:
            SAMPLE.parent.mkdir(parents=True, exist_ok=True)
            SAMPLE.write_bytes(composed)
        if not SAMPLE.is_file() or SAMPLE.read_bytes() != composed:
            sample = SAMPLE.relative_to(ROOT)
            raise Wrong(f"{sample} is not what is composed now: selftest --write, then cargo test")
        manifest = folder / "manifest.json"
        manifest.write_bytes(composed)
        if said := faults(folder, "1.2.3"):
            raise Wrong("the manifest composed is refused: " + "; ".join(said))

        def refused(what, why, change=None):
            """`check` refuses the manifest once `change` has been at it, and says `why`."""
            changed = json.loads(composed)
            if change:
                change(changed)
            manifest.write_text(json.dumps(changed, ensure_ascii=False), encoding="utf-8")
            said = faults(folder, "1.2.3")
            if not any(why in fault for fault in said):
                raise Wrong(f"check says of a manifest with {what}: {said}")

        setup, sums = RELEASE[13], folder / "SHA256SUMS"
        another = {"file": "another-setup.exe", "kind": "installer", "os": "windows", "arch": "x86_64"}
        says = "manifest.json says"
        refused("a file left out", "not each file", lambda m: m["files"].pop(3))
        refused("a file named twice", "not each file", lambda m: m["files"].append(m["files"][0]))
        refused("an entry that is no file", "not each file", lambda m: m["files"].append([setup]))
        refused("another sum", says, lambda m: m["files"][13].update(sha256="0" * 64))
        refused("another size", says, lambda m: m["files"][13].update(size=m["files"][13]["size"] + 1))
        refused("another architecture", says, lambda m: m["files"][0].update(arch="aarch64"))
        refused("an address of a file", says, lambda m: m["files"][13].update(url="https://example.org/"))
        refused("an address of its own", "alone", lambda m: m.update(releases="https://example.org"))
        refused("another version", "of the version", lambda m: m.update(version="1.2.4"))
        refused("no notes in Ukrainian", "say nothing", lambda m: m["notes"].update(uk=" "))
        refused("notes in a third language", "alone", lambda m: m["notes"].update(de="Neu."))
        refused("notes past what is read", "more than", lambda m: m["notes"].update(en="n" * LIMIT))
        # The files themselves against what is said of them, in SHA256SUMS and in the manifest.
        kept = sums.read_text(encoding="utf-8")
        (folder / another["file"]).write_bytes(b"MZ")
        sums.write_text(kept + f"{sha256(b'MZ')}  {another['file']}\n", encoding="utf-8")
        said = entry("ft-station-windows-x86_64-setup.exe", 2, sha256(b"MZ")) | another
        refused("a file that is no release's", "not each file", lambda m: m["files"].append(said))
        sums.write_text(kept + f"{sha256(b'MZ')}  ft-station-{another['file']}\n", encoding="utf-8")
        refused("a file published that it does not name", "not the files of a release")
        sums.write_text(kept.replace(kept[:64], "0" * 64), encoding="utf-8")
        refused("a file SHA256SUMS has another sum of", "not the file's own sum")
        sums.write_text(kept, encoding="utf-8")
        own = (folder / setup).read_bytes()
        (folder / setup).write_bytes(b"")
        refused("a file with nothing in it", "the programs take")
        (folder / setup).unlink()
        refused("a file that is not there", "with its sum in SHA256SUMS")
        (folder / setup).write_bytes(own)
        sums.write_text(kept.replace(setup, "ft-station-windows-riscv-setup.exe"), encoding="utf-8")
        refused("a file SHA256SUMS does not name", "with its sum in SHA256SUMS")
        sums.write_text(kept + "the sum of nothing\n", encoding="utf-8")
        refused("sums that are not sha256sum's", "SHA256SUMS has the line")
        sums.write_text(kept + kept.splitlines()[0] + "\n", encoding="utf-8")
        refused("a file summed twice", "SHA256SUMS has the line")
        sums.write_text(kept, encoding="utf-8")
        manifest.write_bytes(composed)
        if said := faults(folder, "1.2.3"):
            raise Wrong("the manifest composed is refused once all is as it was: " + "; ".join(said))
        longest = max(len((folder / name).read_bytes()) for name in RELEASE)
        if faults(folder, "1.2.3", longest) or len(faults(folder, "1.2.3", longest - 1)) != 1:
            raise Wrong("check does not hold a file to the length the programs take")
        en, uk = "## English\n\nNew.\n\n", "## Українська\n\nНове.\n"
        for text, what in (
            (f"# 1.2.2\n\n{en}{uk}", "of another version"),
            (f"# 1.2.3\n\n{en}", "in one language"),
            (f"# 1.2.3\n\n## English\n\n{uk}", "with nothing in English"),
            (f"# 1.2.3\n\nNew.\n\n{en}{uk}", "with text under no language"),
            (f"# 1.2.3\n\n{en}## Deutsch\n\n{uk}", "with a third language's heading"),
            (f"# 1.2.3\n\n{en}{en}{uk}", "with a language twice"),
            (f"# 1.2.3\n\n## English\n\n{'n' * (NOTES_LIMIT + 1)}\n\n{uk}", "longer than a few lines"),
        ):
            try:
                notes(text, "1.2.3")
            except Wrong:
                continue
            raise Wrong(f"notes {what} are taken")
        if notes(f"# 1.2.3\n\n{en}{uk}", "1.2.3") != {"en": "New.", "uk": "Нове."}:
            raise Wrong("notes in the two languages are not read as written")
        early = compose(folder, "1.2.3-rc.1", f"# 1.2.3-rc.1\n\n{en}{uk}")
        if json.loads(early)["version"] != "1.2.3-rc.1":
            raise Wrong("the manifest of a version before its release is of another")
        for version in ("1.2", "1.2.3.4", "v1.2.3", "1.02.3", "1.2.3-", "1.2.3 rc", "1.2.3-rc/1", ""):
            try:
                compose(folder, version, f"# {version}\n\n{en}{uk}")
            except Wrong:
                continue
            raise Wrong(f"a manifest of the version {version!r} is composed")
    version = cargo_version()
    try:
        notes(NOTES.read_text(encoding="utf-8"), version)
    except (OSError, Wrong) as e:
        raise Wrong(f"{NOTES.name}: {e}. It has the notes of the version in Cargo.toml, {version}") from e
    print(f"manifest: composed and checked as written; {NOTES.name} has the notes of {version}")


def main():
    arguments = sys.argv[1:]
    try:
        if arguments[:1] == ["compose"] and len(arguments) in (3, 4):
            folder, version = pathlib.Path(arguments[1]), arguments[2]
            text = pathlib.Path(arguments[3] if len(arguments) == 4 else NOTES).read_text(encoding="utf-8")
            (folder / "manifest.json").write_bytes(compose(folder, version, text))
        elif arguments[:1] == ["check"] and len(arguments) == 3:
            folder, version = pathlib.Path(arguments[1]), arguments[2]
            if said := faults(folder, version):
                raise Wrong("\n  ".join(["manifest.json is not the release's:", *said]))
            print(f"manifest: the {len(RELEASE)} files of {version} are named, each by its own sum and size")
        elif arguments in (["selftest"], ["selftest", "--write"]):
            selftest(len(arguments) == 2)
        else:
            sys.exit(__doc__.strip())
    except (OSError, Wrong) as e:
        sys.exit(f"manifest: {e}")


if __name__ == "__main__":
    main()
