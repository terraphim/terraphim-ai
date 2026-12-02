"""Run against a real Chrome for Testing profile with Playwright and a local article.

Optionally supply --desktop with --workspace-note to run the online save leg.
The paired profile, workspace and note must be disposable.
"""
import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--browser", type=Path)
    p.add_argument("--x11-shortcut", action="store_true",
                   help="Exercise the real keyboard accelerator on a private X display (requires python-xlib)")
    p.add_argument("--search-server", help="Existing disposable Terraphim HTTP server for the legacy search action")
    p.add_argument("--baseline", type=Path, help="Directory containing the previous extension")
    p.add_argument("--desktop", type=Path, help="Paired Desktop executable to start after offline checks")
    p.add_argument("--workspace-note", type=Path, help="Disposable empty note registered with Desktop")
    p.add_argument("--profile", type=Path, help="Disposable directory for the browser and extension")
    args = p.parse_args()
    if bool(args.desktop) != bool(args.workspace_note):
        p.error("Supply --desktop and --workspace-note together")
    if args.workspace_note and args.workspace_note.read_text().strip():
        p.error("The test writes to an existing empty disposable Markdown file")
    extension = Path(__file__).resolve().parents[1] / "TerraphimAIContext"
    with TemporaryDirectory() as temp, sync_playwright() as playwright:
        work = args.profile or Path(temp)
        work.mkdir(exist_ok=True, parents=True)
        if (work / "profile/Default").exists():
            p.error("Choose a fresh disposable Chrome profile. A pre-paired NativeMessagingHosts directory is supported.")
        unpacked = work / "TerraphimAIContext"
        site = Path(temp) / "www"
        site.mkdir()
        passage = "Publish the quarterly review"
        (site / "index.html").write_text(f'<title>Capture fixture</title><article id="message-42"><p>{passage}</p></article>')
        server = ThreadingHTTPServer(("localhost", 0), partial(SimpleHTTPRequestHandler, directory=site))
        Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://localhost:{server.server_port}/index.html"

        def launch(known_id=None):
            context = playwright.chromium.launch_persistent_context(
                work / "profile", channel="chromium", executable_path=args.browser, headless=not args.x11_shortcut,
                args=[f"--load-extension={unpacked}", f"--disable-extensions-except={unpacked}"]
                     + (["--ozone-platform=x11"] if args.x11_shortcut else []))
            if known_id and not context.service_workers:
                session = context.new_cdp_session(context.pages[0])
                session.send("ServiceWorker.enable")
                session.send("ServiceWorker.startWorker", {"scopeURL": f"chrome-extension://{known_id}/"})
            worker = next(iter(context.service_workers), None) or context.wait_for_event("serviceworker")
            return context, worker, urlsplit(worker.url).netloc

        previous = None
        if args.baseline:
            shutil.copytree(args.baseline, unpacked, dirs_exist_ok=True)
            context, _, previous = launch()
            context.close()
        shutil.copytree(extension, unpacked, dirs_exist_ok=True)
        context, worker, extension_id = launch(previous)
        if previous:
            assert extension_id == previous
        print("Extension ID", extension_id, flush=True)
        assert worker.evaluate("chrome.runtime.getManifest().version") == "0.0.3"
        commands = worker.evaluate("chrome.commands.getAll()")
        assert any(row["name"] == "capture-linked-task" and row["shortcut"] for row in commands)
        page = context.pages[0]
        page.goto(url)
        page.locator("p").click(click_count=3)
        selected = page.evaluate("getSelection().toString().trim()")
        assert selected == passage
        if args.search_server:
            from urllib.parse import parse_qs
            assert urlsplit(args.search_server).hostname in {"localhost", "127.0.0.1"}
            assert worker.evaluate("""async url => {
                await chrome.storage.sync.set({serverUrl:url});
                await api.initialize();
                return api.isConfigured();
            }""", args.search_server)
            with context.expect_page() as search:
                worker.evaluate("""async ([url,text]) => {
                    const [tab] = await chrome.tabs.query({url});
                    return handleContextMenu({menuItemId:'1',selectionText:text,pageUrl:url},tab)
                }""", [url, passage])
            search.value.wait_for_load_state("domcontentloaded")
            target = urlsplit(search.value.url)
            assert target.netloc == urlsplit(args.search_server).netloc and target.path == "/search"
            assert parse_qs(target.query) == {"q": [passage]}
            search.value.close()
            page.bring_to_front()
            page.locator("p").click(click_count=3)
            print("Verified the configured Terraphim search action", flush=True)
        with context.expect_page() as opened:
            if args.x11_shortcut:
                from Xlib import X, XK, display
                from Xlib.ext import xtest
                connection = display.Display()
                windows = connection.screen().root.query_tree().children
                visible = [w for w in windows if w.get_attributes().map_state == X.IsViewable
                           and any("chrom" in name.lower() for name in (w.get_wm_class() or ()))]
                target = max(visible, key=lambda w: w.get_geometry().width * w.get_geometry().height)
                target.set_input_focus(X.RevertToParent, X.CurrentTime)
                connection.sync()
                keys = [connection.keysym_to_keycode(XK.string_to_keysym(key)) for key in ("Control_L", "Shift_L", "y")]
                for key in keys:
                    xtest.fake_input(connection, X.KeyPress, key)
                for key in reversed(keys):
                    xtest.fake_input(connection, X.KeyRelease, key)
                connection.sync()
                connection.close()
            else:
                # Dispatch the extension's real menu handler with the actual tab selection.
                worker.evaluate("""async ([url,text]) => {
                    const [tab] = await chrome.tabs.query({url});
                    return handleContextMenu({menuItemId:'capture-linked-task',selectionText:text,pageUrl:url},tab)
                }""", [url, page.evaluate("getSelection().toString()")])
        form = opened.value
        expect(form.locator("#quotation")).to_have_value(passage)
        expect(form.locator("#sourceUrl")).to_have_value(url + "#message-42")
        expect(form.locator("#sourceKind")).to_have_value("message")
        form.locator("#title").fill("Quarterly review")
        form.locator("#context").fill("#planning")
        expect(form.locator("#status")).to_contain_text("Desktop")
        address = form.url
        draft_id = urlsplit(address).fragment
        form.wait_for_function("async id => (await chrome.storage.local.get('capture:'+id))['capture:'+id]?.context === '#planning'", arg=draft_id)
        context.close()
        context, worker, stable_id = launch(extension_id)
        assert stable_id == extension_id
        form = context.pages[0]
        form.goto(f"chrome-extension://{extension_id}/capture.html")
        form.locator(f'a[href$="#{draft_id}"]').click()
        expect(form.locator("#context")).to_have_value("#planning")
        expect(form.locator("#sourceUrl")).to_have_value(url + "#message-42")
        expect(form.locator("#status")).to_contain_text("Desktop")
        if args.desktop:
            with subprocess.Popen([args.desktop]) as desktop:
                try:
                    path = str(args.workspace_note.resolve())
                    for _ in range(25):
                        form.locator("#retry").click()
                        if form.locator("#destination option").count() > 1:
                            break
                        form.wait_for_timeout(400)
                    form.locator("#destination").select_option(path, timeout=3000)
                    expect(form.locator("#save")).to_be_enabled()
                    assert form.locator("#editor").evaluate("f => f.reportValidity()"), form.locator("#editor :invalid").evaluate_all("es=>es.map(e=>[e.id,e.validationMessage])")
                    pending = form.evaluate("async id => (await chrome.storage.local.get('capture:'+id))['capture:'+id]", draft_id)
                    form.locator("#save").click()
                    expect(form.locator("#status")).to_have_text("Saved in " + path, timeout=15000)
                    note = args.workspace_note.read_text()
                    assert "Quarterly review" in note and passage in note and url + "#message-42" in note
                    assert note.count(draft_id) == 1
                    print("Confirmed Markdown write", flush=True)
                    # A lost acknowledgement may cause the same confirmed request to be delivered again.
                    receipt = form.evaluate("""draft => chrome.runtime.sendNativeMessage(
                        'com.terraphim.desktop.capture',{action:'save',draft})""", pending)
                    assert receipt == {"ok": True, "id": draft_id, "destination": path}
                    assert args.workspace_note.read_text() == note
                    print("Confirmed retry preserved the original note", flush=True)
                    detail = subprocess.check_output(["terraphim-agent", "linked-task", "--workspace",
                                                      str(args.workspace_note.parent), "show", draft_id], text=True)
                    assert passage in detail and url + "#message-42" in detail
                    page = context.new_page()
                    page.goto(url + "#message-42")
                    expect(page.locator(":target p")).to_have_text(passage)
                finally:
                    desktop.terminate()
        else:
            form.locator("#discard").click()
            expect(form.locator("#status")).to_have_text("Draft discarded.")
        form.reload()
        expect(form.locator("#status")).to_contain_text("saved or discarded")
        context.close()
        server.shutdown()
        print("Passed real-browser capture, restart and", "persisted Markdown save" if args.desktop else "discard")


if __name__ == "__main__":
    main()
