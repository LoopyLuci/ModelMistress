"""The Python side of the wormhole interop tests: the Transferd mailbox, and a sender or a receiver that speak text.

Run with the Python of the Transferd GUI (`gui/.venv`), from the `gui` folder, so `transferd_gui` imports. Only the tests in
`tests/interop.rs` start it; they print what they read from these lines.

    peer.py server PORT
    peer.py send MAILBOX TEXT
    peer.py recv MAILBOX CODE ACCEPT       (ACCEPT is 1 or 0)
"""

import asyncio
import sys

from transferd_gui.wormhole import protocol as P
from transferd_gui.wormhole.codes import parse
from transferd_gui.wormhole.server import MailboxServer
from transferd_gui.wormhole.session import Receiver, Sender


class NullTransit:
    """A text offer never opens the overlay, so the transit only has to give a well-formed identity."""

    def __init__(self, name):
        self._identity = P.PeerIdentity("cd" * 32, bytes(2624), name, "", ())

    def local_identity(self):
        return self._identity

    def expect_peer(self, peer):
        print("PEER", peer.name, flush=True)

    async def open(self):
        pass

    async def close(self):
        pass


async def main(argv):
    mode = argv[1]
    if mode == "server":
        server = MailboxServer()
        port = await server.start("127.0.0.1", int(argv[2]))
        print("READY", port, flush=True)
        await asyncio.sleep(3600)
    elif mode == "send":
        sender = Sender(argv[2], transit=NullTransit("python-sender"), offer=P.Offer.for_text(argv[3]))
        code = await sender.start()
        print("CODE", code, flush=True)
        result = await sender.run()
        print("RESULT", "declined" if result.declined else "sent", result.reason or "", flush=True)
    elif mode == "recv":
        receiver = Receiver(argv[2], parse(argv[3]), transit=NullTransit("python-receiver"))
        await receiver.connect()
        offer = await receiver.offer()
        print("OFFER", offer.text, flush=True)
        await receiver.answer(argv[4] == "1", "" if argv[4] == "1" else "no thanks")
        from pathlib import Path
        result = await receiver.finish(Path("."))
        print("RESULT", result.kind, result.text, flush=True)


try:
    asyncio.run(main(sys.argv))
except Exception as exc:  # the Rust test reads this line
    print("ERROR", type(exc).__name__, exc, flush=True)
    sys.exit(1)
