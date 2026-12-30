#!/usr/bin/env python3
"""Lists what the manifest of an app bundle asks for, one fact per line.

Usage: bundle_manifest.py app.aab

  permission <name>
  feature <name> required|optional
  exported <activity|service|receiver|provider> <name> <actions, comma separated>

The manifest in a bundle is a protocol buffer (Resources.proto of aapt2); this
reads the few fields needed, without other tools.
"""
import sys
import zipfile


def fields(data):
    """(number, value) pairs of a message; value is an int or bytes."""
    at = 0

    def varint():
        nonlocal at
        value = shift = 0
        while True:
            byte = data[at]
            at += 1
            value |= (byte & 0x7F) << shift
            if byte < 0x80:
                return value
            shift += 7

    while at < len(data):
        key = varint()
        number, kind = key >> 3, key & 7
        if kind == 0:
            yield number, varint()
        elif kind == 2:
            size = varint()
            yield number, data[at:at + size]
            at += size
        elif kind in (1, 5):
            size = 8 if kind == 1 else 4
            yield number, data[at:at + size]
            at += size
        else:
            raise ValueError(f"unexpected wire type {kind}")


class Element:
    def __init__(self, data):
        self.name, self.attributes, self.children = "", {}, []
        for number, value in fields(data):  # XmlElement
            if number == 3:
                self.name = value.decode()
            elif number == 4:
                attribute = dict(fields(value))  # XmlAttribute
                self.attributes[attribute[2].decode()] = \
                    attribute.get(3, b"").decode()
            elif number == 5:
                node = dict(fields(value))  # XmlNode
                if 1 in node:
                    self.children.append(Element(node[1]))

    def all(self, name):
        return [c for c in self.children if c.name == name]


def main():
    with zipfile.ZipFile(sys.argv[1]) as bundle:
        node = dict(fields(bundle.read("base/manifest/AndroidManifest.xml")))
    manifest = Element(node[1])
    lines = []
    for tag in ("uses-permission", "uses-permission-sdk-23"):
        for e in manifest.all(tag):
            lines.append(f"permission {e.attributes['name']}")
    for e in manifest.all("uses-feature"):
        optional = e.attributes.get("required") == "false"
        lines.append(f"feature {e.attributes.get('name')} "
                     f"{'optional' if optional else 'required'}")
    for application in manifest.all("application"):
        for e in application.children:
            if e.name not in ("activity", "activity-alias", "service",
                              "receiver", "provider"):
                continue
            if e.attributes.get("exported") != "true":
                continue
            actions = [a.attributes["name"] for f in e.all("intent-filter")
                       for a in f.all("action")]
            lines.append(f"exported {e.name} {e.attributes['name']} "
                         f"{','.join(actions) or '-'}")
    print("\n".join(sorted(set(lines))))


if __name__ == "__main__":
    main()
