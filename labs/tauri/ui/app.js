const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const HEIGHT = 36;
const STEP = 24;
const programs = new Map();
let theme = {};
let places = [];
let entries = [];
let here = "";
let past = [];
let selected = -1;
let entering = false;
let turn = 0;
const drawn = new Map();

const picture = (name) => theme[name] ?? theme.text;
const extension = (name) => (name.lastIndexOf(".") > 0 ? name.slice(name.lastIndexOf(".") + 1).toLowerCase() : "");

function program(name) {
  const key = extension(name);
  if (!programs.has(key)) {
    programs.set(key, picture("text"));
    invoke("icon", { extension: key }).then((bytes) => {
      if (!bytes.byteLength) return;
      const text = Array.from(new Uint8Array(bytes), (byte) => String.fromCharCode(byte)).join("");
      programs.set(key, "data:image/png;base64," + btoa(text));
      for (const [i, row] of drawn) {
        const entry = entries[i];
        if (entry && !entry.folder && extension(entry.name) === key) row.firstChild.src = programs.get(key);
      }
    });
  }
  return programs.get(key);
}

function make(i, x, y) {
  const entry = entries[i];
  const row = document.createElement("div");
  row.className = "row" + (i === selected ? " on" : "");
  row.style.top = i * HEIGHT + "px";
  row.dataset.i = i;
  if (entering && i < 40) {
    row.classList.add("enter");
    row.style.setProperty("--x", x + "px");
    row.style.setProperty("--y", y + "px");
    row.style.animationDelay = Math.min(i, 14) * 12 + "ms";
  }
  const image = document.createElement("img");
  image.src = entry.folder ? picture("folder") : program(entry.name);
  row.append(image);
  for (const text of [entry.name, entry.modified, entry.kind, entry.size]) {
    const cell = document.createElement("span");
    cell.textContent = text;
    row.append(cell);
  }
  return row;
}

function draw(x = 0, y = 0) {
  const list = $("list");
  const first = Math.max(0, Math.floor(list.scrollTop / HEIGHT) - 4);
  const last = Math.min(entries.length, Math.ceil((list.scrollTop + list.clientHeight) / HEIGHT) + 4);
  for (const [i, row] of drawn) {
    if (i < first || i >= last) {
      row.remove();
      drawn.delete(i);
    }
  }
  for (let i = first; i < last; i++) {
    if (!drawn.has(i)) {
      const row = make(i, x, y);
      drawn.set(i, row);
      $("canvas").append(row);
    }
  }
}

async function show(path, x, y) {
  const mine = ++turn;
  let status;
  let found = [];
  try {
    found = await invoke("list", { path });
    status = found.length + " items";
  } catch (error) {
    status = String(error);
  }
  const above = await invoke("parent", { path });
  if (mine !== turn) return;
  entries = found;
  here = path;
  selected = -1;
  $("location").textContent = path;
  $("status").textContent = status;
  $("back").disabled = !past.length;
  $("up").disabled = !above;
  $("up").onclick = () => go(above, -STEP, 0);
  const current = places.findIndex((place) => place.path === path);
  document.querySelectorAll("nav button").forEach((button, i) => button.classList.toggle("on", i === current));
  $("pill").style.opacity = current < 0 ? 0 : 1;
  if (current >= 0) $("pill").style.transform = `translateY(${current * 38}px)`;
  drawn.clear();
  $("canvas").replaceChildren();
  $("canvas").style.height = entries.length * HEIGHT + "px";
  $("list").scrollTop = 0;
  entering = true;
  draw(x, y);
  entering = false;
}

async function go(path, x, y) {
  if (path === here) return;
  if (here) past.push(here);
  await show(path, x, y);
}

function visit(i) {
  const before = places.findIndex((place) => place.path === here);
  return go(places[i].path, 0, i > before ? STEP : -STEP);
}

$("back").onclick = () => past.length && show(past.pop(), -STEP, 0);
$("theme").onclick = () => {
  $("theme").textContent = document.documentElement.classList.toggle("dark") ? "Light" : "Dark";
};
$("list").onscroll = () => draw();
$("canvas").onclick = (event) => {
  const row = event.target.closest(".row");
  if (!row) return;
  drawn.get(selected)?.classList.remove("on");
  selected = Number(row.dataset.i);
  row.classList.add("on");
};
$("canvas").ondblclick = (event) => {
  const row = event.target.closest(".row");
  if (!row) return;
  const entry = entries[Number(row.dataset.i)];
  if (entry.folder) go(entry.path, STEP, 0);
  else invoke("open_file", { path: entry.path });
};
addEventListener("resize", () => draw());

const frame = () => new Promise(requestAnimationFrame);
const wait = (time) => new Promise((done) => setTimeout(done, time));

function summary(label, values) {
  values.sort((a, b) => a - b);
  const at = (share) => values[Math.min(Math.floor(values.length * share), values.length - 1)] ?? 0;
  return invoke("report", {
    line: `${label} ${at(0.5).toFixed(2)} ${at(0.95).toFixed(2)} ${at(1).toFixed(2)} ${values.length}`,
  });
}

async function test(big) {
  let gaps = [];
  let last = 0;
  let metering = true;
  const meter = (now) => {
    if (last) gaps.push(now - last);
    last = now;
    if (metering) requestAnimationFrame(meter);
  };
  requestAnimationFrame(meter);
  await wait(960);
  gaps = [];
  const opened = [];
  for (let i = 0; i < 30; i++) {
    const asked = performance.now();
    await visit(i % Math.min(places.length, 6));
    await frame();
    if (i) opened.push(performance.now() - asked);
    await wait(640);
  }
  await summary("switch", gaps);
  await summary("open", opened);
  const asked = performance.now();
  await go(big, STEP, 0);
  await frame();
  await summary("big", [performance.now() - asked]);
  await wait(640);
  gaps = [];
  for (let i = 0; i < 200; i++) {
    $("list").scrollTop += 60;
    await wait(16);
  }
  await summary("scroll", gaps);
  metering = false;
  await visit(0);
  await wait(960);
  await invoke("report", { line: "settled" });
}

invoke("start").then(async (start) => {
  document.documentElement.classList.toggle("still", !start.motion);
  for (const [name, drawing] of Object.entries(start.icons)) {
    theme[name] = "data:image/svg+xml," + encodeURIComponent(drawing);
  }
  places = start.places;
  places.forEach((place, i) => {
    const button = document.createElement("button");
    const image = document.createElement("img");
    image.src = picture(place.icon);
    button.append(image, place.name);
    button.onclick = () => visit(i);
    document.querySelector("nav").append(button);
  });
  if (places.length) await visit(0);
  await frame();
  await frame();
  if (start.testing) {
    await invoke("report", { line: "ready" });
    test(start.big);
  }
});
