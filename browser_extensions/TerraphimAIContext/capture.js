const host = "com.terraphim.desktop.capture";
const id = location.hash.slice(1);
const key = "capture:" + id;
const fields = ["title", "quotation", "sourceKind", "sourceUrl", "destination", "context"];
const byId = id => document.getElementById(id);
const status = message => { byId("status").textContent = message; };
let draft;
let saved = false;
let busy = false;
let write = Promise.resolve();

function remember() {
  if (!draft || saved) return write;
  const snapshot = { id };
  for (const name of fields) snapshot[name] = byId(name).value;
  draft = snapshot;
  write = write.catch(() => {}).then(() => chrome.storage.local.set({[key]: snapshot}));
  return write;
}

async function request(message) {
  let response;
  try {
    response = await chrome.runtime.sendNativeMessage(host, message);
  } catch {
    throw new Error("Desktop is unavailable. Open the paired app, then reconnect. Your draft is kept here.");
  }
  if (!response?.ok) throw new Error(response?.error || "Desktop did not confirm the request.");
  return response;
}

async function connect() {
  if (busy || saved) return;
  busy = true;
  byId("retry").disabled = true;
  byId("save").disabled = true;
  try {
    const result = await request({action: "destinations"});
    const choice = byId("destination");
    const previous = choice.value;
    choice.replaceChildren(new Option("Choose a note", ""));
    for (const note of result.notes) choice.add(new Option(note.label, note.path));
    choice.value = previous;
    status(result.warning || (result.notes.length ? "" : "Choose a task workspace containing a Markdown note in Desktop."));
  } catch (error) { status(error.message); }
  finally { busy = false; byId("retry").disabled = false; byId("save").disabled = false; }
}

byId("editor").addEventListener("input", () => remember().catch(() => status("Chrome could not keep your edits. Check browser storage.")));
byId("retry").addEventListener("click", connect);
byId("editor").addEventListener("submit", async event => {
  event.preventDefault();
  if (busy || saved) return;
  busy = true;
  const controls = [...byId("editor").elements];
  try {
    const url = new URL(byId("sourceUrl").value);
    if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) throw new Error("Use an HTTP or HTTPS source link without credentials.");
    await remember();
    for (const control of controls) control.disabled = true;
    status("Saving in Desktop…");
    const result = await request({action: "save", draft});
    if (result.id !== id || result.destination !== draft.destination) throw new Error("Desktop returned a different receipt. Your draft has been kept.");
    saved = true;
    await chrome.storage.local.remove(key);
    byId("editor").hidden = true;
    status("Saved in " + result.destination);
  } catch (error) {
    byId("save").querySelector("span").textContent = "Retry save";
    status(error.message);
  }
  finally { busy = false; for (const control of controls) control.disabled = false; }
});
byId("discard").addEventListener("click", async () => {
  if (busy) return;
  saved = true;
  await write.catch(() => {});
  await chrome.storage.local.remove(key);
  byId("editor").hidden = true;
  status("Draft discarded.");
});

async function initialise() {
  byId("extension-id").textContent = chrome.runtime.id;
  if (!id) {
    const entries = Object.entries(await chrome.storage.local.get(null)).filter(([key]) => /^capture:[0-9A-HJKMNP-TV-Z]{26}$/.test(key));
    byId("pending").hidden = false;
    for (const [, item] of entries) {
      const a = document.createElement("a");
      a.textContent = item.title || "Untitled task";
      a.href = chrome.runtime.getURL("capture.html#" + item.id);
      const li = document.createElement("li");
      li.append(a);
      byId("pending").querySelector("ul").append(li);
    }
    if (!entries.length) status("No pending drafts.");
    return;
  }
  draft = (await chrome.storage.local.get(key))[key];
  if (!draft) { status("This draft has been saved or discarded."); return; }
  if (draft.destination) byId("destination").add(new Option(draft.destination, draft.destination));
  for (const name of fields) byId(name).value = draft[name];
  byId("editor").hidden = false;
  await connect();
}
initialise().catch(error => status(error.message));
// A pending-draft link can change only the fragment of the current page.
window.addEventListener("hashchange", () => location.reload());
