// Drives index.html in headless Chromium against a fake Web Serial port
// that mimics the firmware: it tracks the source and target from the
// commands it receives and emits status lines every 100 ms.
const { chromium } = require("playwright-core");
const page_url = "file://" + require("path").join(__dirname, "index.html");

const fake = () => {
    window.__sent = [];
    window.__fw = { src: "pot", tgt: 0, forcePot: false };
    let ctrl;
    const readable = new ReadableStream({ start(c) { ctrl = c; } });
    const enc = new TextEncoder();
    setInterval(() => {
        const fw = window.__fw;
        if (fw.forcePot) { fw.src = "pot"; fw.tgt = 0; }
        ctrl.enqueue(enc.encode(`S src=${fw.src} tgt=${fw.tgt} out=${fw.tgt} us=${1000 + fw.tgt} pot=0 arm=1 oled=0\n`));
    }, 100);
    const dec = new TextDecoder();
    const writable = new WritableStream({
        write(chunk) {
            for (const line of dec.decode(chunk).split("\n").filter(Boolean)) {
                window.__sent.push(line);
                const fw = window.__fw;
                if (fw.forcePot) continue;
                if (line.startsWith("t ")) { fw.src = "usb"; fw.tgt = Math.round(parseFloat(line.slice(2)) * 10); }
                else if (line === "s") { fw.src = "usb"; fw.tgt = 0; }
                else if (line === "p") { fw.src = "pot"; fw.tgt = 0; }
            }
        },
    });
    const port = { open: async () => {}, close: async () => {}, readable, writable };
    Object.defineProperty(navigator, "serial", { value: { requestPort: async () => port } });
};

(async () => {
    const browser = await chromium.launch();
    const page = await browser.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    await page.addInitScript(fake);
    await page.goto(page_url);
    const sent = () => page.evaluate(() => window.__sent.slice());
    const check = (name, ok, detail) => { console.log((ok ? "PASS " : "FAIL ") + name + (ok ? "" : "  " + JSON.stringify(detail))); if (!ok) process.exitCode = 1; };

    await page.click("#connect");
    await page.waitForTimeout(300);
    check("connected", (await page.textContent("#conn")) === "connected", await page.textContent("#conn"));

    // Untimed run at 40 %: keepalives continue.
    await page.fill("#secs", "0");
    await page.fill("#speedNum", "40");
    await page.dispatchEvent("#speedNum", "change");
    await page.click("#run");
    await page.waitForTimeout(1500);
    let s = await sent();
    const t40 = s.filter((l) => l === "t 40").length;
    check("run sends t 40 and keepalives", t40 >= 3, s);
    check("readout shows 40.0", (await page.textContent("#out")) === "40.0", await page.textContent("#out"));

    // Slider move while running sends the new speed.
    await page.fill("#speedNum", "55.5");
    await page.dispatchEvent("#speedNum", "change");
    await page.waitForTimeout(200);
    check("speed change while running", (await sent()).includes("t 55.5"), await sent());

    // Escape stops; no keepalives afterwards.
    await page.keyboard.press("Escape");
    await page.waitForTimeout(100);
    const nStop = (await sent()).length;
    check("escape sends s", (await sent()).at(-1) === "s", await sent());
    await page.waitForTimeout(800);
    check("no keepalive after stop", (await sent()).length === nStop, (await sent()).slice(nStop));

    // Timed run: stops by itself after ~1 s.
    await page.fill("#secs", "1");
    await page.click("#run");
    await page.waitForTimeout(1600);
    s = await sent();
    check("timed run ends with s", s.at(-1) === "s" && s.slice(nStop).includes("t 55.5"), s.slice(nStop));

    // Firmware falls back to the knob mid-run: page ends the run.
    await page.fill("#secs", "0");
    await page.click("#run");
    await page.waitForTimeout(800);
    await page.evaluate(() => { window.__fw.forcePot = true; });
    await page.waitForTimeout(400);
    const n2 = (await sent()).length;
    await page.waitForTimeout(1000);
    check("fallback to knob ends the run", (await sent()).length === n2, (await sent()).slice(n2));
    check("fallback logged", (await page.textContent("#log")).includes("returned control to the knob"), await page.textContent("#log"));

    // Knob button.
    await page.evaluate(() => { window.__fw.forcePot = false; });
    await page.click("#knob");
    await page.waitForTimeout(100);
    check("knob sends p", (await sent()).at(-1) === "p", (await sent()).slice(-3));

    check("no page errors", errors.length === 0, errors);
    await browser.close();
})();
