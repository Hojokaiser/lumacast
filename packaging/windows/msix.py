#!/usr/bin/env python3
"""Makes the Microsoft Store package (MSIX) without Windows tools, or checks one.

  msix.py pack <folder with lumacast.exe and Assets/> <app version> <out.msix>
  msix.py check <file.msix>

An MSIX is a zip with a manifest, a list of SHA-256 sums of every 64 KB (the block map) and a list of file types.
It isn't signed: the Store does that. Files are stored uncompressed, which keeps the block map simple.
Without Store values in identity.json it gets the unsigned test identity, which Windows 11 installs with
Add-AppxPackage -AllowUnsigned (as administrator). Adapted from AudioDeck's packaging/windows/msix.py.
"""
import base64, hashlib, json, pathlib, re, sys, zipfile
import xml.etree.ElementTree as ET
from urllib.parse import quote, unquote
from xml.sax.saxutils import quoteattr, escape

HERE = pathlib.Path(__file__).resolve().parent
BLOCK = 65536
MAP = "{http://schemas.microsoft.com/appx/2010/blockmap}"
FOUNDATION = "{http://schemas.microsoft.com/appx/manifest/foundation/windows10}"
TYPES = {"exe": "application/x-msdownload", "json": "application/json", "png": "image/png", "jpg": "image/jpeg", "webp": "image/webp",
         "txt": "text/plain", "md": "text/markdown", "xml": "application/vnd.ms-appx.manifest+xml"}
HEAD = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'


def store_version(v):
    """The Store wants four numbers, the last 0: 2026.12.14.22.17 becomes 2026.1214.2217.0."""
    year, month, day, hour, minute = (int(x) for x in v.split("."))
    return f"{year}.{month * 100 + day}.{hour * 100 + minute}.0"


def hashes(data):
    return [base64.b64encode(hashlib.sha256(data[i:i + BLOCK]).digest()).decode() for i in range(0, len(data), BLOCK)]


def pack(folder, version, out):
    ident = json.loads((HERE / "identity.json").read_text())
    if not all(ident.values()):
        print("note: packaging/windows/identity.json is empty, so this is the unsigned test package: the Store won't accept it", file=sys.stderr)
        ident = {"name": "io.github.lumacast.Lumacast", "publisher": "CN=Lumacast Test, OID.2.25.311729368913984317654407730594956997722=1",
                 "publisherDisplayName": "LumaCast"}
    values = {"IDENTITY_NAME": ident["name"], "PUBLISHER": ident["publisher"], "PUBLISHER_DISPLAY_NAME": ident["publisherDisplayName"],
              "VERSION": store_version(version)}
    template = re.sub(r"<!--.*?-->\n", "", (HERE / "msix" / "AppxManifest.xml").read_text(), count=1, flags=re.S)
    manifest = re.sub("@(\\w+)@", lambda m: escape(values[m[1]], {'"': "&quot;"}), template)
    files = [(p.relative_to(folder).as_posix(), p.read_bytes()) for p in sorted(folder.rglob("*")) if p.is_file()]
    files.append(("AppxManifest.xml", manifest.encode()))

    kinds = sorted({n.rsplit(".", 1)[-1].lower() for n, _ in files if "." in n.rsplit("/", 1)[-1]})
    if odd := [n for n, _ in files if n.rsplit(".", 1)[-1].lower() not in TYPES]:
        sys.exit(f"error: no file type known for {odd}")
    types = HEAD + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' + "".join(f'<Default Extension="{k}" ContentType="{TYPES[k]}"/>' for k in kinds) \
        + '<Override PartName="/AppxBlockMap.xml" ContentType="application/vnd.ms-appx.blockmap+xml"/></Types>'
    blockmap = HEAD + '<BlockMap xmlns="http://schemas.microsoft.com/appx/2010/blockmap" HashMethod="http://www.w3.org/2001/04/xmlenc#sha256">'
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as z:
        def put(name, data):
            i = zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0))
            i.create_system = 0
            z.writestr(i, data)
        for name, data in files:
            part = quote(name, safe="/!$&'()+,;=@-._~")  # names in the zip are URIs, names in the block map are Windows paths
            put(part, data)
            blockmap += f'<File Name={quoteattr(name.replace("/", chr(92)))} Size="{len(data)}" LfhSize="{30 + len(part)}">' + "".join(f'<Block Hash="{h}"/>' for h in hashes(data)) + "</File>"
        put("AppxBlockMap.xml", (blockmap + "</BlockMap>").encode())
        put("[Content_Types].xml", types.encode())


def check(path):
    """Reads the package back the way Windows does: every file listed, every sum right, everything the manifest names present."""
    bad = []
    with zipfile.ZipFile(path) as z, open(path, "rb") as raw:
        infos = {unquote(i.filename): i for i in z.infolist()}
        root = ET.fromstring(z.read("AppxBlockMap.xml"))
        listed = {f.get("Name").replace("\\", "/"): f for f in root.iter(MAP + "File")}
        special = {"AppxBlockMap.xml", "[Content_Types].xml"}
        bad += [f"not in the block map: {n}" for n in infos.keys() - listed.keys() - special] + [f"missing: {n}" for n in listed.keys() - infos.keys()]
        for n, f in listed.items():
            if n not in infos: continue
            i = infos[n]; data = z.read(i)
            raw.seek(i.header_offset + 26); lens = raw.read(4)
            lfh = 30 + int.from_bytes(lens[:2], "little") + int.from_bytes(lens[2:], "little")
            if int(f.get("Size")) != len(data) or int(f.get("LfhSize")) != lfh or [b.get("Hash") for b in f.iter(MAP + "Block")] != hashes(data): bad.append(f"wrong sums: {n}")
        m = ET.fromstring(z.read("AppxManifest.xml"))
        i = m.find(FOUNDATION + "Identity")
        if not re.fullmatch(r"[1-9]\d*\.\d+\.\d+\.0", i.get("Version")): bad.append("version " + i.get("Version"))
        if not re.fullmatch(r"[A-Za-z0-9.-]{3,50}", i.get("Name")): bad.append("name " + i.get("Name"))
        named = [v for e in m.iter() for k, v in e.attrib.items() if k == "Executable" or k.endswith("Logo")] + [e.text for e in m.iter(FOUNDATION + "Logo")]
        bad += [f"the manifest names a missing file: {v}" for v in named if v.replace("\\", "/") not in infos]
    if bad: sys.exit("error: " + "\n".join(bad))
    print(f"{path}: {len(listed)} files, {i.get('Name')} {i.get('Version')}, ok")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["pack", folder, version, out]: pack(pathlib.Path(folder), version, out); check(out)
        case ["check", path]: check(path)
        case _: sys.exit(__doc__)
