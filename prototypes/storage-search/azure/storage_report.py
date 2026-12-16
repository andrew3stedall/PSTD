"""Read-only Blob inventory. Use an Azure managed identity with container read/list."""
import argparse
from collections import Counter
import json
import re

from azure.identity import ManagedIdentityCredential
from azure.storage.blob import ContainerClient


def measure(items):
    totals = Counter()
    for item in items:
        totals[item.name.split("/", 1)[0]] += item.size
    return dict(current_bytes=sum(totals.values()), by_root=dict(totals))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("account")
    parser.add_argument("container", choices=["mail-unload", "mail-index"])
    args = parser.parse_args()
    if not re.fullmatch("[a-z0-9]{3,24}", args.account):
        parser.error("use an Azure public cloud storage account name")
    with ManagedIdentityCredential() as identity, ContainerClient(
        f"https://{args.account}.blob.core.windows.net", args.container,
        credential=identity,
    ) as container:
        print(json.dumps(measure(container.list_blobs()), sort_keys=True))
