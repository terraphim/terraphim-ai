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
        unpacked = work / "TerraphimAIContext"
        site = Path(temp) / "www"
        site.mkdir()
        passage = "Publish the quarterly review"
        (site / "index.html").write_text(f'<article id="message-42"><p>{passage}</p></article>')
        server = ThreadingHTTPServer(("localhost", 0), partial(SimpleHTTPRequestHandler, directory=site))
        Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://localhost:{server.server_port}/index.html"

        def launch(known_id=None):
            context = playwright.chromium.launch_persistent_context(
                work / "profile", channel="chromium", executable_path=args.browser,
                args=[f"--load-extension={unpacked}", f"--disable-extensions-except={unpacked}"])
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
        # Invoke the installed menu handler with a real tab and real selection.
        with context.expect_page() as opened:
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
        form.get_by_role("link", name="Quarterly review").click()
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
                    form.locator("#save").click()
                    expect(form.locator("#status")).to_have_text("Saved in " + path, timeout=15000)
                    note = args.workspace_note.read_text()
                    assert "Quarterly review" in note and passage in note and url + "#message-42" in note
                    assert note.count(draft_id) == 1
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
