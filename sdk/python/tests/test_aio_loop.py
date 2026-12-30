"""The event loop keeps turning during a search, measured without a timer.

`test_aio.test_the_event_loop_keeps_turning` counts 5 ms ticks, which the
Windows timer (15.6 ms) and a busy macOS runner can't deliver. Here the loop
spins with `sleep(0)` while one search is in flight, so only its turns count."""

import array
import asyncio
import os
import tempfile
import unittest

import flats.aio


class TestLoop(unittest.IsolatedAsyncioTestCase):
    async def test_the_event_loop_turns_during_a_search(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = await flats.aio.open(os.path.join(tmp, "db"))
            try:
                await db.execute(
                    "CREATE COLLECTION big (id INT PRIMARY KEY, vector VECTOR(256)) WITH (capacity = 100000);"
                )
                v = array.array("f", [0.01] * 256)
                await db.insert("big", ({"id": i, "vector": v} for i in range(50000)))
                most = 0
                for _ in range(20):
                    call = asyncio.ensure_future(db.search("big", v, k=5))
                    turns = 0
                    while not call.done():
                        await asyncio.sleep(0)
                        turns += 1
                    self.assertEqual(len(await call), 5)
                    most = max(most, turns)
                # On the loop's own thread a search is over in one turn.
                self.assertGreaterEqual(most, 10)
            finally:
                await db.close()
