"use strict";

const $ = (id) => document.getElementById(id);
const TOKEN = "tbt-sync-token";

function show(id) {
  for (const view of ["setup", "login", "home"]) $(view).hidden = view !== id;
}

function say(text) {
  $("message").textContent = text;
}

async function api(method, path, body) {
  const headers = {};
  const token = sessionStorage.getItem(TOKEN);
  if (token) headers.Authorization = `Bearer ${token}`;
  if (body) headers["Content-Type"] = "application/json";
  const res = await fetch(`/api/v1/${path}`, {
    method,
    headers,
    body: body && JSON.stringify(body),
  });
  const text = await res.text();
  if (res.ok) return text ? JSON.parse(text) : null;
  let error = {};
  try {
    error = JSON.parse(text).error;
  } catch {}
  if (error.code === "unauthorized") {
    sessionStorage.removeItem(TOKEN);
    show("login");
  }
  throw new Error(error.message || `The server answered ${res.status}.`);
}

async function login(username, password) {
  const { token } = await api("POST", "login", { username, password });
  sessionStorage.setItem(TOKEN, token);
  await home();
}

function cell(row, content) {
  row.insertCell().append(content);
}

async function home() {
  const s = await api("GET", "status");
  const n = (v) => v.toLocaleString();
  $("totals").textContent =
    `Logged in as ${s.username}. ${n(s.events)} events, ${n(s.sessions)} sessions, ${n(s.messages)} messages stored.`;
  $("devices").hidden = s.devices.length === 0;
  $("no-devices").hidden = s.devices.length > 0;
  const rows = $("devices").tBodies[0];
  rows.replaceChildren();
  for (const d of s.devices) {
    const row = rows.insertRow();
    cell(row, d.name);
    cell(row, n(d.events));
    cell(row, d.last_seen ? new Date(d.last_seen).toLocaleString() : "never");
    if (d.active) {
      const button = document.createElement("button");
      button.className = "plain";
      button.textContent = "Log out";
      button.setAttribute("aria-label", `Log out ${d.name}`);
      button.onclick = () =>
        run(async () => {
          await api("DELETE", `devices/${d.id}`);
          await home();
          say(`${d.name} is logged out. Its data stays.`);
        });
      cell(row, button);
    } else {
      cell(row, "logged out");
    }
  }
  show("home");
}

async function run(action) {
  say("");
  try {
    await action();
  } catch (e) {
    say(e.message);
  }
}

function onSubmit(id, action) {
  $(id).addEventListener("submit", async (event) => {
    event.preventDefault();
    const form = event.target;
    const button = form.querySelector("button");
    button.disabled = true;
    await run(async () => {
      await action(Object.fromEntries(new FormData(form)));
      form.reset();
    });
    button.disabled = false;
  });
}

onSubmit("setup", async ({ setup_code, username, password, repeat }) => {
  if (password !== repeat) throw new Error("The passwords do not match.");
  await api("POST", "setup", { setup_code, username, password });
  show("login");
  await login(username, password);
});
onSubmit("login", ({ username, password }) => login(username, password));
onSubmit("password", async (body) => {
  await api("POST", "password", body);
  await home();
  say("Password changed. Log in again on your other PCs.");
});
$("logout").onclick = () =>
  run(async () => {
    await api("POST", "logout");
    sessionStorage.removeItem(TOKEN);
    show("login");
  });

run(async () => {
  const { setup_required } = await api("GET", "info");
  if (setup_required) {
    sessionStorage.removeItem(TOKEN);
    show("setup");
  } else if (sessionStorage.getItem(TOKEN)) {
    await home();
  } else {
    show("login");
  }
});
