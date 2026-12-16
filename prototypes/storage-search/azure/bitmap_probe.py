"""Loopback-only integration test. No account credentials or real email data."""
import json
import subprocess
import tempfile
import uuid
import zlib
from pathlib import Path

from azure.core import MatchConditions
from azure.core.exceptions import ResourceModifiedError
from azure.storage.blob import BlobServiceClient
from storage_report import measure

BITS = 65536
SIZE = BITS // 8
DOCS = 45_000_000


def read_span(blob, etag, total, span):
    """One bounded range with snapshot and integrity checks."""
    start, length, crc = span
    if start < 0 or not 0 < length <= 4 * 1024**2 or start + length > total:
        raise ValueError("invalid range")
    responses = []

    def record(response):
        raw = response.http_response
        responses.append((raw.status_code, raw.headers.get("Content-Range")))

    data = blob.download_blob(
        offset=start, length=length, etag=etag,
        match_condition=MatchConditions.IfNotModified, raw_response_hook=record,
    ).readall()
    expected = f"bytes {start}-{start + length - 1}/{total}"
    if responses != [(206, expected)] or len(data) != length or zlib.crc32(data) != crc:
        raise ValueError("invalid blob response")
    return data


def rust_block(container, tmp):
    binary = Path(__file__).resolve().parents[1] / "target/release/storage-search"
    source = tmp / "emails.ndjson"
    with source.open("w") as out:
        for i in range(BITS):
            subject = "invoice" if i % 2 == 0 else "other"
            print(json.dumps(dict(key=str(i), sent=-i, subject=subject,
                                  sender="", sources=[])), file=out)
    index = tmp / "index"
    subprocess.run([binary, "build", source, index], check=True)
    manifest = (index / "v1").read_bytes()
    assert zlib.crc32(manifest[:-4]) == int.from_bytes(manifest[-4:], "little")
    blob = container.get_blob_client("rust/data")
    size = (index / "data").stat().st_size
    with (index / "data").open("rb") as data:
        etag = blob.upload_blob(data, overwrite=False)["etag"]

    def get(span):
        return json.loads(read_span(blob, etag, size, span))

    seg = get(json.loads(manifest[:-4])[0])
    slot = zlib.crc32(b"invoice") % 4096
    group = get(seg["directory"][slot // 64])
    page = get(group[slot % 64])
    span = page["invoice"]["ids"]["Dense"]
    assert read_span(blob, etag, size, span) == b"\x55" * SIZE
    print("Rust pack bytes", size, "invoice [offset,length,crc32]", span)


def full_width(container, tmp):
    # Two independent test predicates on dense IDs. No email content simulated.
    # A matches even IDs. B matches IDs whose bit 1 is set.
    path = tmp / "dense.bin"
    spans = [[], []]
    with path.open("wb") as file:
        for term, pattern in enumerate((0x55, 0xCC)):
            for base in range(0, DOCS, BITS):
                n = min(DOCS - base, BITS)
                block = bytes([pattern]) * (n // 8) + bytes(SIZE - n // 8)
                spans[term].append((file.tell(), SIZE, zlib.crc32(block)))
                file.write(block)
    blob = container.get_blob_client("generation/dense.bin")
    with path.open("rb") as file:
        etag = blob.upload_blob(file, overwrite=False)["etag"]
    total = path.stat().st_size
    assert total == 2 * 687 * SIZE
    assert measure(container.list_blobs())["by_root"]["generation"] == total
    for number in (0, 343, 686):
        a, b = [int.from_bytes(read_span(blob, etag, total, term[number]), "little")
                for term in spans]
        hits = a & b
        count = min(BITS, DOCS - number * BITS)
        assert hits.bit_count() == count // 4 and hits.bit_length() <= count
        assert hits & 255 == 0x44
        print("block", number, "matches", hits.bit_count(), "payload bytes", 2 * SIZE)
    # Full scan control. Coalesce contiguous ranges without holding the index.
    found = reads = 0
    for first in range(0, 687, 128):
        masks = []
        for term in spans:
            group = term[first:first+128]
            offset = group[0][0]
            length = len(group) * SIZE
            with path.open("rb") as src:
                src.seek(offset)
                crc = zlib.crc32(src.read(length))
            masks.append(int.from_bytes(read_span(blob, etag, total,
                                                  (offset, length, crc)), "little"))
            reads += 1
        found += (masks[0] & masks[1]).bit_count()
    assert found == DOCS // 4
    print("Full intersection", found, "matches,", reads, "coalesced range reads")
    bad = list(spans[0][0])
    bad[2] ^= 1
    try:
        read_span(blob, etag, total, bad)
    except ValueError:
        pass
    else:
        raise AssertionError("accepted wrong CRC")
    blob.upload_blob(bytes(SIZE), overwrite=True)
    try:
        read_span(blob, etag, total, spans[0][0])
    except ResourceModifiedError:
        pass
    else:
        raise AssertionError("accepted changed generation")
    print("PASS", DOCS, "IDs,", total, "bytes, rejected wrong CRC and stale ETag")


if __name__ == "__main__":
    with BlobServiceClient.from_connection_string("UseDevelopmentStorage=true") as client:
        container = client.create_container("probe-" + uuid.uuid4().hex)
        try:
            with tempfile.TemporaryDirectory() as directory:
                rust_block(container, Path(directory))
                full_width(container, Path(directory))
        finally:
            container.delete_container()
