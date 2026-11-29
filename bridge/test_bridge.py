"""Tests for the USB bridge.

Runner and parsing are tested directly. The rest runs the real bridge
against a fake firmware on a pseudo-terminal, so the bridge opens a real tty
with pyserial. The fake mimics the firmware's protocol: it tracks who
controls the motor from the commands it receives, sends a status line every
100 ms, and returns control to the knob after 2 s without a command.
"""

from __future__ import annotations

import asyncio
import json
import os
import threading
import time
import tty

import pytest
import serial
from playwright.async_api import async_playwright

from spin_bridge import (
    KEEPALIVE_S,
    Bridge,
    Runner,
    parse_status,
    throttle_command,
    valid_number,
)

# --- pure logic ---


def test_throttle_command_format():
    assert throttle_command(40) == "t 40"
    assert throttle_command(55.5) == "t 55.5"
    assert throttle_command(12.34) == "t 12.3"
    assert throttle_command(0) == "t 0"


def test_parse_status():
    line = (
        "S src=local tgt=425 out=300 us=1300 pot=7 arm=0 set=425 run=1 timer=1"
        " left=295 preset=300 oled=1 oled2=0"
    )
    assert parse_status(line) == {
        "src": "local",
        "tgt": 425,
        "out": 300,
        "us": 1300,
        "pot": 7,
        "arm": 0,
        "set": 425,
        "run": 1,
        "timer": 1,
        "left": 295,
        "preset": 300,
        "oled": 1,
        "oled2": 0,
    }
    for junk in ["", "E bad command", "S", "S src=usb", "S out=1 junk", "Sx src=usb out=1"]:
        assert parse_status(junk) is None, junk


def test_valid_number():
    assert valid_number(40, 0, 100) == 40.0
    assert valid_number(0.5, 0, 100) == 0.5
    for bad in [None, "40", True, -1, 101, float("nan"), float("inf"), [40]]:
        assert valid_number(bad, 0, 100) is None, bad


def test_runner_keepalive_and_timer():
    r = Runner()
    assert r.tick(0.0) == ([], None)
    assert r.run(40, 1.0, now=10.0) == ["t 40"]
    assert r.tick(10.1) == ([], None)
    assert r.tick(10.0 + KEEPALIVE_S) == (["t 40"], None)
    assert r.seconds_left(10.5) == pytest.approx(0.5)
    assert r.tick(11.0) == (["s"], "timer done, stopped")
    assert not r.running
    assert r.seconds_left(11.0) is None
    assert r.tick(20.0) == ([], None)


def test_runner_untimed_run_and_speed_changes():
    r = Runner()
    assert r.set_speed(30, now=0.0) == []  # not running: just remembered
    assert r.run(30, 0, now=1.0) == ["t 30"]
    assert r.set_speed(55.5, now=1.1) == ["t 55.5"]
    assert r.tick(100.0) == (["t 55.5"], None)  # no timer, still running
    assert r.stop(now=101.0) == ["s"]
    assert r.knob(now=102.0) == ["p"]
    assert not r.running


def test_runner_ends_run_when_firmware_returns_to_knob():
    r = Runner()
    r.run(40, 0, now=0.0)
    # Stale status from before the run command: ignored.
    assert r.on_status({"src": "local", "out": 0}, now=0.2) is None
    assert r.running
    assert r.on_status({"src": "usb", "out": 400}, now=1.0) is None
    note = r.on_status({"src": "local", "out": 0}, now=3.0)
    assert note and "knob" in note
    assert not r.running
    assert r.tick(3.5) == ([], None)  # no keepalive grabs control back


class DyingPort:
    """Serial port stand-in that plays a script of read results; an
    exception in the script is raised instead of returning data."""

    in_waiting = 1

    def __init__(self, script: list) -> None:
        self.script = script

    def read(self, _n: int) -> bytes:
        item = self.script.pop(0)
        if isinstance(item, Exception):
            raise item
        return item


def test_reader_keeps_the_last_line_before_a_failure():
    # The final "\n" arrives, then the drain read fails because the device
    # is gone: the completed line must still be handled.
    bridge = Bridge("unused")
    got: list[str] = []
    bridge._call = lambda fn, *args: got.append(args[0])
    port = DyingPort([b"E", b" bye", b"\n", serial.SerialException("gone")])
    bridge._read_lines(port)  # type: ignore[arg-type]
    assert got == ["E bye"]


# --- fake firmware on a pty ---


class FakeFirmware:
    TIMEOUT_S = 2.0

    def __init__(self) -> None:
        self.master, self.slave = os.openpty()
        # Raw slave: no echo of status lines back into the fake, no line
        # editing. pyserial sets this too, but only once the bridge opens it.
        tty.setraw(self.slave)
        os.set_blocking(self.master, False)
        self.path = os.ttyname(self.slave)
        self.received: list[str] = []
        self.src = "local"
        self.tgt = 0
        self.last_cmd = 0.0
        self._quit = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _handle(self, line: str) -> None:
        self.received.append(line)
        self.last_cmd = time.monotonic()
        if line.startswith("t "):
            self.src, self.tgt = "usb", round(float(line[2:]) * 10)
        elif line == "s":
            self.src, self.tgt = "usb", 0
        elif line == "p":
            self.src, self.tgt = "local", 0

    def _run(self) -> None:
        buf = b""
        next_status = 0.0
        while not self._quit.is_set():
            try:
                buf += os.read(self.master, 256)
            except BlockingIOError:
                pass
            except OSError:
                return
            *lines, buf = buf.split(b"\n")
            for line in lines:
                self._handle(line.decode().strip())
            now = time.monotonic()
            if self.src == "usb" and now - self.last_cmd > self.TIMEOUT_S:
                self.src, self.tgt = "local", 0
            if now >= next_status:
                next_status = now + 0.1
                status = f"S src={self.src} tgt={self.tgt} out={self.tgt} us={1000 + self.tgt} pot=0 arm=1 oled=0\n"
                try:
                    os.write(self.master, status.encode())
                except BlockingIOError:
                    pass  # nobody reading: drop, as the firmware does
                except OSError:
                    return
            time.sleep(0.01)

    def unplug(self) -> None:
        self._quit.set()
        self._thread.join()
        os.close(self.master)

    def close(self) -> None:
        if not self._quit.is_set():
            self.unplug()
        os.close(self.slave)


@pytest.fixture
def fw():
    fake = FakeFirmware()
    yield fake
    fake.close()


async def wait_for(pred, timeout=3.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if pred():
            return
        await asyncio.sleep(0.02)
    raise AssertionError("condition not met in time")


class Page:
    """WebSocket client that keeps the bridge's latest state and logs."""

    def __init__(self, ws) -> None:
        self.ws = ws
        self.state: dict = {}  # empty until the first state message
        self.logs: list[str] = []
        self._task = asyncio.create_task(self._recv())

    async def _recv(self) -> None:
        async for msg in self.ws:
            m = json.loads(msg.data)
            if m["type"] == "state":
                self.state = m
            else:
                self.logs.append(m["text"])

    async def send(self, obj) -> None:
        await self.ws.send_str(json.dumps(obj))

    async def close(self) -> None:
        await self.ws.close()
        await self._task


async def open_page(client) -> Page:
    page = Page(await client.ws_connect("/ws"))
    await wait_for(lambda: page.state.get("dev") is not None)
    return page


# --- bridge over WebSocket ---


async def test_keepalives_hold_control_until_stop(aiohttp_client, fw):
    client = await aiohttp_client(Bridge(fw.path).app())
    page = await open_page(client)
    assert page.state["port"] == fw.path
    await page.send({"cmd": "run", "speed": 40, "secs": 0})
    await wait_for(lambda: "t 40" in fw.received)
    await wait_for(lambda: page.state["dev"]["out"] == 400 and page.state["running"])
    # Longer than the firmware's 2 s timeout: the bridge's keepalives hold it.
    await asyncio.sleep(2.5)
    assert fw.src == "usb" and fw.tgt == 400
    await page.send({"cmd": "speed", "speed": 55.5})
    await wait_for(lambda: fw.tgt == 555)
    await page.send({"cmd": "stop"})
    await wait_for(lambda: fw.received[-1] == "s")
    n = len(fw.received)
    await asyncio.sleep(0.6)
    assert len(fw.received) == n, "keepalives after stop"
    await page.close()


async def test_timed_run_stops_itself(aiohttp_client, fw):
    client = await aiohttp_client(Bridge(fw.path).app())
    page = await open_page(client)
    await page.send({"cmd": "run", "speed": 30, "secs": 1})
    await wait_for(lambda: page.state["left"] is not None)
    await wait_for(lambda: fw.received[-1:] == ["s"], timeout=2.0)
    await wait_for(lambda: not page.state["running"])
    assert "timer done, stopped" in page.logs
    await page.close()


async def test_last_page_closing_stops_the_motor(aiohttp_client, fw):
    client = await aiohttp_client(Bridge(fw.path).app())
    first = await open_page(client)
    second = await open_page(client)
    await first.send({"cmd": "run", "speed": 40, "secs": 0})
    await wait_for(lambda: fw.tgt == 400)
    await first.close()
    await asyncio.sleep(0.3)
    assert fw.tgt == 400, "one page still open: keep running"
    await second.close()
    await wait_for(lambda: fw.received[-1] == "s" and fw.tgt == 0)


async def test_bad_requests_are_refused(aiohttp_client, fw):
    client = await aiohttp_client(Bridge(fw.path).app())
    page = await open_page(client)
    for req in [
        {"cmd": "run", "speed": 150, "secs": 0},
        {"cmd": "run", "speed": 40, "secs": -1},
        {"cmd": "run", "speed": "40"},
        {"cmd": "spin"},
        [1, 2],
    ]:
        await page.send(req)
    await page.ws.send_str("not json")
    await wait_for(lambda: len(page.logs) >= 6)
    assert fw.received == []
    assert not page.state["running"]
    await page.close()


async def test_unplugged_device_ends_the_run(aiohttp_client, fw):
    client = await aiohttp_client(Bridge(fw.path).app())
    page = await open_page(client)
    await page.send({"cmd": "run", "speed": 40, "secs": 0})
    await wait_for(lambda: page.state["running"])
    fw.unplug()
    await wait_for(lambda: page.state["port"] is None)
    assert not page.state["running"] and page.state["dev"] is None
    assert "device disconnected" in page.logs
    await page.send({"cmd": "run", "speed": 40, "secs": 0})
    await wait_for(lambda: "no device connected" in page.logs)
    await page.close()


async def test_firmware_fallback_to_knob_ends_the_run(aiohttp_client, fw):
    client = await aiohttp_client(Bridge(fw.path).app())
    page = await open_page(client)
    await page.send({"cmd": "run", "speed": 40, "secs": 0})
    await wait_for(lambda: fw.tgt == 400)
    await asyncio.sleep(0.6)
    fw._handle("p")  # as if the firmware reset or timed out on its own
    await wait_for(lambda: not page.state["running"])
    assert any("knob" in line for line in page.logs)
    n = len(fw.received)
    await asyncio.sleep(0.6)
    assert len(fw.received) == n, "keepalive grabbed control back"
    await page.close()


# --- the real page in a headless browser ---


async def test_page_drives_the_bridge(aiohttp_server, fw):
    server = await aiohttp_server(Bridge(fw.path).app())
    async with async_playwright() as pw:
        browser = await pw.chromium.launch()
        page = await browser.new_page()
        errors: list[str] = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        await page.goto(str(server.make_url("/")))

        await page.wait_for_function("document.getElementById('out').textContent === '0.0'")
        assert fw.path in (await page.text_content("#conn") or "")
        assert await page.is_enabled("#run")

        await page.fill("#secs", "0")
        await page.fill("#speedNum", "40")
        await page.dispatch_event("#speedNum", "change")
        await page.click("#run")
        await wait_for(lambda: fw.tgt == 400)
        await page.wait_for_function("document.getElementById('out').textContent === '40.0'")
        assert "running" in (await page.text_content("#src") or "")

        await page.keyboard.press("Escape")
        await wait_for(lambda: fw.received[-1] == "s")
        await page.click("#knob")
        await wait_for(lambda: fw.received[-1] == "p")
        await page.wait_for_function("document.getElementById('src').textContent.includes('knob')")

        await page.fill("#secs", "1")
        await page.click("#run")
        await page.wait_for_function("document.getElementById('left').textContent.endsWith('s left')")
        await wait_for(lambda: fw.received[-1] == "s", timeout=2.0)
        await page.wait_for_function("document.getElementById('log').textContent.includes('timer done')")

        assert errors == []
        await browser.close()
