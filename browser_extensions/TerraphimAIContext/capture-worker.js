// Executed in the active frame only after a user invokes Capture.
function selectedPassage() {
  const selection = window.getSelection();
  let text = selection?.toString() ?? "";
  const field = document.activeElement;
  if (field instanceof HTMLTextAreaElement || (field instanceof HTMLInputElement && field.type === "text")) {
    text = field.value.slice(field.selectionStart, field.selectionEnd) || text;
  }
  const node = selection?.anchorNode?.parentElement;
  const message = node?.closest("[data-permalink], article[id], [id^='message-'], [id^='chat-messages-']");
  let link;
  if (message) {
    const url = new URL(location.href);
    if (message.dataset.permalink) {
      try {
        const candidate = new URL(message.dataset.permalink, url);
        if (candidate.origin === url.origin) link = candidate.href;
      } catch { /* An invalid page hint leaves the page link available. */ }
    } else {
      url.hash = message.id;
      link = url.href;
    }
  }
  return { text, page: location.href, link, focused: document.hasFocus() };
}

function newCaptureId() {
  const alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
  let bits = BigInt(Date.now());
  for (const byte of crypto.getRandomValues(new Uint8Array(10))) bits = (bits << 8n) | BigInt(byte);
  let id = "";
  for (let i = 0; i < 26; i++, bits >>= 5n) id = alphabet[Number(bits & 31n)] + id;
  return id;
}

async function captureSelection(tab, info) {
  if (!tab?.id) throw new Error("Select text in a web page first.");
  let passage;
  try {
    const target = info ? {tabId: tab.id, frameIds: [info.frameId ?? 0]} : {tabId: tab.id, allFrames: true};
    const frames = await chrome.scripting.executeScript({target, func: selectedPassage});
    passage = frames.map(frame => frame.result).find(item => item?.text && (info ? item.text === info.selectionText : item.focused));
  } catch (error) {
    if (!info?.selectionText) throw new Error("Chrome cannot read a selection on this page.");
  }
  const quotation = info?.selectionText ?? passage?.text;
  const sourceUrl = passage?.link || info?.frameUrl || info?.pageUrl || passage?.page;
  if (!quotation?.trim()) throw new Error("Select the passage you want to capture.");
  if (quotation.length > 12000) throw new Error("Select a passage of 12,000 characters or fewer.");
  if (!/^https?:\/\//i.test(sourceUrl || "")) throw new Error("Choose a page with an HTTP or HTTPS link.");
  const id = newCaptureId();
  const draft = { id, quotation, sourceUrl, sourceKind: passage?.link ? "message" : "page",
    title: quotation.trim().split(/\r?\n/)[0].slice(0, 140), destination: "", context: "" };
  await chrome.storage.local.set({["capture:" + id]: draft});
  await chrome.tabs.create({url: chrome.runtime.getURL("capture.html#" + id)});
}

chrome.commands.onCommand.addListener(async (command, tab) => {
  if (command !== "capture-linked-task") return;
  try {
    const active = tab ?? (await chrome.tabs.query({active: true, lastFocusedWindow: true}))[0];
    await captureSelection(active);
  } catch (error) { showNotification("Capture selection", error.message); }
});
