#!/usr/bin/env python3
"""Build a real VS Code extension package (.vsix) from editors/vscode.

A .vsix is what `code --install-extension` understands; it registers the
extension properly (extensions.json, correct data dir for VS Code,
Code - OSS, VSCodium, Cursor...). Copying the folder into
~/.vscode/extensions by hand is NOT enough on current VS Code versions:
the extension may be listed but its grammar/completions never load.

Usage: make-vsix.py OUT.vsix
The output is byte-deterministic.
"""
import json
import sys
import zipfile
from pathlib import Path
from xml.sax.saxutils import escape, quoteattr

REPO = Path(__file__).resolve().parent.parent.parent
SRC = REPO / "editors" / "vscode"
FIXED_TIME = (2026, 12, 5, 0, 0, 0)

CONTENT_TYPES = """<?xml version="1.0" encoding="utf-8"?>
<Types>
  <Default Extension=".json" ContentType="application/json"/>
  <Default Extension=".js" ContentType="application/javascript"/>
  <Default Extension=".md" ContentType="text/markdown"/>
  <Default Extension=".vsixmanifest" ContentType="text/xml"/>
</Types>
"""


def manifest(pkg: dict) -> str:
    cats = ",".join(pkg.get("categories", []))
    tags = ",".join(pkg.get("keywords", []))
    engine = pkg["engines"]["vscode"]
    home = pkg.get("homepage", "")
    return f"""<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Identity Language="en-US" Id={quoteattr(pkg["name"])} Version={quoteattr(pkg["version"])} Publisher={quoteattr(pkg["publisher"])}/>
    <DisplayName>{escape(pkg.get("displayName", pkg["name"]))}</DisplayName>
    <Description xml:space="preserve">{escape(pkg.get("description", ""))}</Description>
    <Tags>{escape(tags)}</Tags>
    <Categories>{escape(cats)}</Categories>
    <GalleryFlags>Public</GalleryFlags>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value={quoteattr(engine)}/>
      <Property Id="Microsoft.VisualStudio.Code.ExtensionDependencies" Value=""/>
      <Property Id="Microsoft.VisualStudio.Code.ExtensionPack" Value=""/>
      <Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value="workspace"/>
      <Property Id="Microsoft.VisualStudio.Code.LocalizedLanguages" Value=""/>
      <Property Id="Microsoft.VisualStudio.Services.Links.Learn" Value={quoteattr(home)}/>
    </Properties>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code"/>
  </Installation>
  <Dependencies/>
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true"/>
  </Assets>
</PackageManifest>
"""


def main() -> int:
    if len(sys.argv) != 2:
        sys.exit("usage: make-vsix.py OUT.vsix")
    out = Path(sys.argv[1])
    out.parent.mkdir(parents=True, exist_ok=True)
    pkg = json.loads((SRC / "package.json").read_text())

    def add(zf, name, data):
        zi = zipfile.ZipInfo(name, FIXED_TIME)
        zi.compress_type = zipfile.ZIP_DEFLATED
        zi.external_attr = 0o644 << 16
        zf.writestr(zi, data)

    with zipfile.ZipFile(out, "w") as zf:
        add(zf, "[Content_Types].xml", CONTENT_TYPES)
        add(zf, "extension.vsixmanifest", manifest(pkg))
        for f in sorted(SRC.rglob("*")):
            if f.is_file():
                add(zf, "extension/" + f.relative_to(SRC).as_posix(), f.read_bytes())
    print(f"wrote {out} ({pkg['publisher']}.{pkg['name']} {pkg['version']})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
