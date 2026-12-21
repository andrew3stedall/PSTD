"""Expose the owner-only mail-index socket on a TCP port inside an SPCS service.

    python3 relay.py SOCKET PORT

One Unix connection per TCP connection, bytes passed through unchanged, Nagle disabled.
For a private SPCS endpoint only: the relay adds no authentication of its own, and the
service still requires a policy bearer token on every search.
"""
import asyncio
import socket
import sys


async def pipe(reader, writer):
    try:
        while data := await reader.read(1 << 16):
            writer.write(data)
            await writer.drain()
    finally:
        writer.close()


async def handle(reader, writer, path):
    writer.get_extra_info("socket").setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    try:
        ur, uw = await asyncio.open_unix_connection(path)
    except OSError:
        writer.close()
        return
    await asyncio.gather(pipe(reader, uw), pipe(ur, writer), return_exceptions=True)


async def main(path, port):
    server = await asyncio.start_server(lambda r, w: handle(r, w, path), "0.0.0.0", port)
    print(f"relay listening on {port}", flush=True)
    async with server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1], int(sys.argv[2])))
