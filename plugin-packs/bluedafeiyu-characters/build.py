#!/usr/bin/env python3
import argparse
import hashlib
import json
from pathlib import Path
import zipfile


ROOT = Path(__file__).resolve().parent
ORIGIN = "https://xn--pssy23gqgbz2d718b.com"
VERSION = "2026.11.11.1"


def encoded(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def digest(content):
    return hashlib.sha256(content).hexdigest()


def profile(character):
    source = character["source_character_id"]
    return {
        "id": character["id"],
        "name": character["name"],
        "aliases": character["aliases"],
        "context_aliases": character["context_aliases"],
        "description": character["description"],
        "sources": [
            {
                "id": "bluedafeiyu-character",
                "url": f"{ORIGIN}/zh-hant/characters/{source}.html",
                "version": "蓝色大肥鱼角色目录；资料快照 2026-11-11",
            },
            {
                "id": "bluedafeiyu-design",
                "url": f"{ORIGIN}/zh-hant/works/{character['work_slug']}.html",
                "version": f"{character['author']}；{character['license_kind']}；{character['license_note']}",
            },
        ],
        "variants": [
            {
                "id": character["work_slug"],
                "name": character["variant_name"],
                "description": character["variant_description"],
                "source_ids": ["bluedafeiyu-design"],
                "reference": None,
            }
        ],
    }


def members():
    characters = json.loads((ROOT / "characters.json").read_text(encoding="utf-8"))
    source = json.loads((ROOT / "source.json").read_text(encoding="utf-8"))
    identities = {character["id"] for character in characters}
    mappings = {mapping["character_id"] for mapping in source["character_mappings"]}
    if len(identities) != 24 or identities != mappings:
        raise ValueError("24 reviewed character identities must match source mappings")
    result = {"source.json": encoded(source), "README.md": (ROOT / "README.md").read_bytes()}
    profiles = []
    for character in characters:
        value = profile(character)
        content = encoded(value)
        if len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()) > 8192:
            raise ValueError(f"Profile exceeds 8192 bytes: {character['id']}")
        if any(len(item["version"]) > 256 for item in value["sources"]):
            raise ValueError(f"Source version exceeds 256 characters: {character['id']}")
        path = f"characters/{character['id']}.json"
        result[path] = content
        profiles.append({"path": path, "sha256": digest(content)})
    manifest = {
        "schema_version": 1,
        "id": "bluedafeiyu.characters",
        "name": "蓝色大肥鱼 · AI 娘角色与梗图",
        "version": VERSION,
        "description": "可选角色资料来源：24位具体角色候选、完整公开作品目录与可筛选梗图。作品按用户选择采用，安装不自动启用或改变人格。",
        "author": "Bilistream 资料整理；原作品作者见各作品来源",
        "homepage": f"{ORIGIN}/zh-hant/characters.html",
        "minimum_reader": 7,
        "source": {"path": "source.json", "sha256": digest(result["source.json"])},
        "profiles": profiles,
        "files": [{"path": "README.md", "sha256": digest(result["README.md"])}],
    }
    result["manifest.json"] = encoded(manifest)
    if sum(map(len, result.values())) > 2 * 1024 * 1024:
        raise ValueError("Expanded plugin exceeds 2 MiB")
    return result


def main():
    parser = argparse.ArgumentParser(description="Build the independently installable character source plugin")
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    arguments.output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(arguments.output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for path, content in sorted(members().items()):
            item = zipfile.ZipInfo(path, date_time=(2026, 11, 11, 0, 0, 0))
            item.compress_type = zipfile.ZIP_DEFLATED
            item.external_attr = 0o100644 << 16
            archive.writestr(item, content, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    content = arguments.output.read_bytes()
    if len(content) > 3 * 1024 * 1024 - 4096:
        arguments.output.unlink()
        raise ValueError("Compressed plugin exceeds shared upload ceiling")
    print(json.dumps({"path": str(arguments.output), "version": VERSION, "bytes": len(content), "sha256": digest(content)}, ensure_ascii=False))


if __name__ == "__main__":
    main()
