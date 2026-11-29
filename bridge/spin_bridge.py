"""USB bridge between the spin coater firmware and its web page.

Opens the XIAO ESP32-C3's USB serial port, serves web/index.html, and relays
between the two over a WebSocket at /ws.

The bridge, not the page, owns a run: the speed, the stop timer, and the
keepalives the firmware needs (it stops the motor after 2 s without a
command while the host holds control). When the last page disconnects the
bridge stops the motor, so nothing keeps spinning with no page to stop it.

Serial protocol (firmware side): the host sends `t <percent>`, `s` (stop),
`p` (back to the knob and buttons); the device sends `S key=value ...` status lines at
10 Hz and `E ...` error lines.

WebSocket protocol (page side), JSON messages:
- page to bridge: {"cmd": "run", "speed": 40, "secs": 30} (secs 0 = no
  timer), {"cmd": "speed", "speed": 55}, {"cmd": "stop"}, {"cmd": "knob"}
- bridge to page: {"type": "state", "port", "dev", "running", "speed",
  "left"} and {"type": "log", "text"}
"""

from __future__ import annotations

import argparse
import asyncio
import json
import math
import threading
import time
import webbrowser
from dataclasses import dataclass
from pathlib import Path
from typing import AsyncIterator

import serial
from aiohttp import WSMsgType, web
from serial.tools import list_ports

PAGE = Path(__file__).resolve().parent.parent / "web" / "index.html"

# Espressif's USB vendor ID; the ESP32-C3's built-in USB Serial/JTAG uses it.
ESPRESSIF_VID = 0x303A
# Resend the setpoint this often while running; the firmware gives up after 2 s.
KEEPALIVE_S = 0.4
# How often the bridge checks the stop timer and keepalive.
TICK_S = 0.1
# Status lines sent before the device handled a run command still say
# src=local; only a src=local this long after the run started means the
# firmware took control back.
FALLBACK_GRACE_S = 0.5
# Longest run timer accepted.
MAX_SECS = 24 * 3600


def throttle_command(speed: float) -> str:
    """Firmware command for a throttle in percent, at 0.1 % resolution."""
    return f"t {round(speed, 1):g}"


def parse_status(line: str) -> dict[str, int | str] | None:
    """Fields of a firmware status line `S src=usb tgt=425 out=300 ...`."""
    if not line.startswith("S "):
        return None
    fields: dict[str, int | str] = {}
    for item in line[2:].split():
        key, sep, value = item.partition("=")
        if not sep:
            return None
        fields[key] = int(value) if value.isdigit() else value
    if "src" not in fields or "out" not in fields:
        return None
    return fields


def valid_number(value: object, low: float, high: float) -> float | None:
    """`value` as a float if it is a JSON number within [low, high]."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    if not math.isfinite(value) or not low <= value <= high:
        return None
    return float(value)


@dataclass
class Runner:
    """What the host wants the motor to do, and the commands that keep it so.

    Every method takes the current monotonic time and returns the firmware
    command lines to send.
    """

    running: bool = False
    speed: float = 20.0
    deadline: float | None = None
    started: float = 0.0
    last_sent: float = -math.inf

    def _send(self, line: str, now: float) -> list[str]:
        self.last_sent = now
        return [line]

    def _end(self) -> None:
        self.running = False
        self.deadline = None

    def run(self, speed: float, secs: float, now: float) -> list[str]:
        self.running = True
        self.speed = speed
        self.started = now
        self.deadline = now + secs if secs > 0 else None
        return self._send(throttle_command(speed), now)

    def set_speed(self, speed: float, now: float) -> list[str]:
        self.speed = speed
        return self._send(throttle_command(speed), now) if self.running else []

    def stop(self, now: float) -> list[str]:
        self._end()
        return self._send("s", now)

    def knob(self, now: float) -> list[str]:
        self._end()
        return self._send("p", now)

    def abandon(self) -> None:
        """Forget the run without sending anything (the device is gone)."""
        self._end()

    def seconds_left(self, now: float) -> float | None:
        if not self.running or self.deadline is None:
            return None
        return max(0.0, self.deadline - now)

    def tick(self, now: float) -> tuple[list[str], str | None]:
        """Stop when the timer runs out; otherwise resend the setpoint when due.
        Returns the commands and a note for the log, if any."""
        if not self.running:
            return [], None
        if self.deadline is not None and now >= self.deadline:
            return self.stop(now), "timer done, stopped"
        if now - self.last_sent >= KEEPALIVE_S:
            return self._send(throttle_command(self.speed), now), None
        return [], None

    def on_status(self, fields: dict[str, int | str], now: float) -> str | None:
        """End the run if the firmware gave control back to the knob and
        buttons (host timeout, a reset, or someone used them); keepalives
        would otherwise silently spin the motor back up. Returns a note for
        the log, if any."""
        if self.running and fields.get("src") != "usb" and now - self.started > FALLBACK_GRACE_S:
            self._end()
            return "control went back to the knob and buttons; press Run to resume"
        return None


class Bridge:
    """Serial port reader thread plus the aiohttp app serving the page."""

    def __init__(self, port: str | None = None) -> None:
        # Fixed serial port, or None to use the first Espressif device found.
        self.port_arg = port
        self.runner = Runner()
        self.clients: set[web.WebSocketResponse] = set()
        self.serial: serial.Serial | None = None
        self.port_name: str | None = None
        self.last_status: dict[str, int | str] | None = None
        self._loop: asyncio.AbstractEventLoop | None = None
        self._quit = threading.Event()

    def app(self) -> web.Application:
        app = web.Application()
        app.router.add_get("/", self._index)
        app.router.add_get("/ws", self._websocket)
        app.cleanup_ctx.append(self._lifecycle)
        return app

    async def _lifecycle(self, _app: web.Application) -> AsyncIterator[None]:
        self._loop = asyncio.get_running_loop()
        reader = threading.Thread(target=self._serial_thread, name="serial", daemon=True)
        reader.start()
        ticker = asyncio.create_task(self._tick_loop())
        yield
        ticker.cancel()
        if self.runner.running:
            self._write(self.runner.stop(time.monotonic()))
        for ws in list(self.clients):
            await ws.close()
        self._quit.set()
        await asyncio.to_thread(reader.join, 2)

    # --- serial side (reader thread) ---

    def _serial_thread(self) -> None:
        while not self._quit.is_set():
            name = self.port_arg or find_port()
            try:
                ser = serial.Serial(name, 115200, timeout=0.2) if name else None
            except (serial.SerialException, OSError):
                ser = None
            if ser is None:
                self._quit.wait(1.0)
                continue
            self._call(self._on_serial, ser, name)
            self._read_lines(ser)
            ser.close()
            self._call(self._on_serial, None, None)
            self._quit.wait(1.0)

    def _read_lines(self, ser: serial.Serial) -> None:
        """Hand each received line to the event loop until the port fails."""
        buf = b""
        while not self._quit.is_set():
            data = b""
            failure = None
            try:
                data = ser.read(1)
                if data:
                    data += ser.read(ser.in_waiting)
            except (serial.SerialException, OSError) as exc:
                failure = exc
            # Lines read before a failure still count: they may be the
            # device's last words.
            buf += data
            *lines, buf = buf.split(b"\n")
            for raw in lines:
                line = raw.decode("ascii", "replace").strip()
                if line:
                    self._call(self._on_line, line)
            if len(buf) > 1000:
                buf = b""
            if failure is not None:
                return

    def _call(self, fn, *args) -> None:
        assert self._loop is not None
        self._loop.call_soon_threadsafe(fn, *args)

    # --- event loop side ---

    def _on_serial(self, ser: serial.Serial | None, name: str | None) -> None:
        self.serial = ser
        self.port_name = name
        self.last_status = None
        if ser is None:
            self.runner.abandon()
        self._log(f"device connected on {name}" if ser else "device disconnected")
        self._broadcast_state()

    def _on_line(self, line: str) -> None:
        fields = parse_status(line)
        if fields is None:
            self._log(line)
            return
        self.last_status = fields
        note = self.runner.on_status(fields, time.monotonic())
        if note:
            self._log(note)
        self._broadcast_state()

    def _write(self, lines: list[str]) -> None:
        if self.serial is None:
            return
        try:
            self.serial.write("".join(line + "\n" for line in lines).encode("ascii"))
        except (serial.SerialException, OSError):
            pass  # the reader thread notices the port is gone

    async def _tick_loop(self) -> None:
        while True:
            await asyncio.sleep(TICK_S)
            lines, note = self.runner.tick(time.monotonic())
            self._write(lines)
            if note:
                self._log(note)
                self._broadcast_state()

    def handle_request(self, req: object) -> None:
        """Apply one message from a page."""
        now = time.monotonic()
        if not isinstance(req, dict):
            self._log(f"bad request: {req}")
            return
        cmd = req.get("cmd")
        if cmd in ("run", "speed") and self.serial is None:
            self._log("no device connected")
            return
        if cmd == "run":
            speed = valid_number(req.get("speed"), 0, 100)
            secs = valid_number(req.get("secs", 0), 0, MAX_SECS)
            if speed is None or secs is None:
                self._log(f"bad run request: {req}")
                return
            self._write(self.runner.run(speed, secs, now))
        elif cmd == "speed":
            speed = valid_number(req.get("speed"), 0, 100)
            if speed is None:
                self._log(f"bad speed request: {req}")
                return
            self._write(self.runner.set_speed(speed, now))
        elif cmd == "stop":
            self._write(self.runner.stop(now))
        elif cmd == "knob":
            self._write(self.runner.knob(now))
        else:
            self._log(f"unknown request: {req}")
            return
        self._broadcast_state()

    def state(self) -> dict:
        return {
            "type": "state",
            "port": self.port_name,
            "dev": self.last_status,
            "running": self.runner.running,
            "speed": self.runner.speed,
            "left": self.runner.seconds_left(time.monotonic()),
        }

    def _broadcast(self, msg: dict) -> None:
        text = json.dumps(msg)
        for ws in list(self.clients):
            if not ws.closed:
                asyncio.ensure_future(ws.send_str(text))

    def _broadcast_state(self) -> None:
        self._broadcast(self.state())

    def _log(self, text: str) -> None:
        print(text, flush=True)
        self._broadcast({"type": "log", "text": text})

    async def _index(self, _request: web.Request) -> web.FileResponse:
        return web.FileResponse(PAGE)

    async def _websocket(self, request: web.Request) -> web.WebSocketResponse:
        ws = web.WebSocketResponse(heartbeat=2.0)
        await ws.prepare(request)
        self.clients.add(ws)
        await ws.send_str(json.dumps(self.state()))
        try:
            async for msg in ws:
                if msg.type != WSMsgType.TEXT:
                    continue
                try:
                    req = json.loads(msg.data)
                except ValueError:
                    self._log("bad request: not JSON")
                    continue
                self.handle_request(req)
        finally:
            self.clients.discard(ws)
            # No page left to stop the motor from: stop it now.
            if not self.clients and self.runner.running:
                self._write(self.runner.stop(time.monotonic()))
                self._log("last page closed, stopped")
        return ws


def find_port() -> str | None:
    """First serial port belonging to an Espressif USB device."""
    for info in sorted(list_ports.comports(), key=lambda p: p.device):
        if info.vid == ESPRESSIF_VID:
            return info.device
    return None


def main() -> None:
    ap = argparse.ArgumentParser(description="Web page and USB bridge for the spin coater.")
    ap.add_argument("--port", help="serial port (default: first Espressif USB device)")
    ap.add_argument(
        "--host",
        default="127.0.0.1",
        help="address to serve on (default 127.0.0.1; anything else lets other "
        "machines on the network run the motor)",
    )
    ap.add_argument("--http-port", type=int, default=8000, help="web port (default 8000)")
    ap.add_argument("--open", action="store_true", help="open the page in the default browser")
    args = ap.parse_args()

    url = f"http://{'localhost' if args.host == '127.0.0.1' else args.host}:{args.http_port}/"
    app = Bridge(args.port).app()
    if args.open:

        async def open_browser(_app: web.Application) -> None:
            webbrowser.open(url)

        app.on_startup.append(open_browser)
    web.run_app(app, host=args.host, port=args.http_port, print=lambda _: print(f"Spin coater page: {url}", flush=True))


if __name__ == "__main__":
    main()
