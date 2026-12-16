#!/usr/bin/env python3
"""Copy an image inside one registry and give every layer new content.

An engine that has the same layer under any other name skips its download, so
a pull of a well-known image can look cold and is not. Usage:
unique.py REGISTRY NAME:TAG TARGET:TAG COPIES
writes TARGET:TAG-0, TARGET:TAG-1 and so on, all different.
"""
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import io
import json
import os
import sys
import tarfile
from urllib.parse import urljoin
import urllib.request

KINDS = ("application/vnd.oci.image.manifest.v1+json",
         "application/vnd.docker.distribution.manifest.v2+json")


def request(method, url, data=None, **headers):
    headers = {key.replace("_", "-"): value for key, value in headers.items()}
    return urllib.request.urlopen(urllib.request.Request(url, data=data, method=method, headers=headers))


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


def changed(layer, number):
    """The same files and one more with random content."""
    output = io.BytesIO()
    with tarfile.open(fileobj=io.BytesIO(layer)) as old, tarfile.open(fileobj=output, mode="w") as new:
        for member in old:
            new.addfile(member, old.extractfile(member) if member.isreg() else None)
        extra = tarfile.TarInfo(f"bench-layer-{number}")
        extra.size = 64
        new.addfile(extra, io.BytesIO(os.urandom(64)))
    return output.getvalue()


class Registry:
    def __init__(self, host):
        self.base = f"http://{host}/v2"

    def blob(self, repository, name):
        with request("GET", f"{self.base}/{repository}/blobs/{name}") as reply:
            return reply.read()

    def upload(self, repository, data):
        name = digest(data)
        with request("POST", f"{self.base}/{repository}/blobs/uploads/", b"") as reply:
            place = urljoin(f"{self.base}/", reply.headers["Location"])
        mark = "&" if "?" in place else "?"
        url = f"{place}{mark}digest={name}"
        request("PUT", url, data, Content_Type="application/octet-stream").close()
        return {"digest": name, "size": len(data)}

    def manifest(self, repository, tag):
        with request("GET", f"{self.base}/{repository}/manifests/{tag}", Accept=", ".join(KINDS)) as reply:
            manifest = json.load(reply)
        if manifest.get("mediaType") not in KINDS:
            raise SystemExit("expected the manifest of one platform")
        return manifest

    def config(self, repository, tag):
        manifest = self.manifest(repository, tag)
        return json.loads(self.blob(repository, manifest["config"]["digest"]))


def copy(registry, manifest, config, layers, repository, tag):
    manifest, config = json.loads(json.dumps(manifest)), json.loads(json.dumps(config))
    diffs = []
    for number, layer in enumerate(layers):
        content = changed(layer, number)
        diffs.append(digest(content))
        manifest["layers"][number].update(registry.upload(repository, gzip.compress(content, 6)))
    config["rootfs"]["diff_ids"] = diffs
    manifest["config"].update(registry.upload(repository, json.dumps(config).encode()))
    request("PUT", f"{registry.base}/{repository}/manifests/{tag}", json.dumps(manifest).encode(),
            Content_Type=manifest["mediaType"]).close()


def main():
    host, source, target, copies = sys.argv[1:]
    registry = Registry(host)
    (source, tag), (target, new_tag) = source.rsplit(":", 1), target.rsplit(":", 1)
    manifest, config = registry.manifest(source, tag), registry.config(source, tag)
    layers = []
    for layer in manifest["layers"]:
        if not layer["mediaType"].endswith("gzip"):
            raise SystemExit(f"expected gzip layers, not {layer['mediaType']}")
        layers.append(gzip.decompress(registry.blob(source, layer["digest"])))
    # zlib releases the interpreter lock.
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        jobs = [pool.submit(copy, registry, manifest, config, layers, target, f"{new_tag}-{number}")
                for number in range(int(copies))]
        for job in jobs:
            job.result()


if __name__ == "__main__":
    main()
