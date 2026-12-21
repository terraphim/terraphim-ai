# Terraphim Context search extension to allow quick search of selected text from the browser in Terraphim and add content to logseq


Originally  inspired [SearchTool]("https://github.com/anurag-ks/SearchTool.git")

### Capture a linked task in Desktop

In the extension popup, choose **Open pending drafts**, expand **Connect to Desktop**, and copy the extension ID. In the packaged Desktop app, select your notes workspace, open **Task settings** from the command palette and pair the ID for your browser.

Select a passage on a web page. Use **Capture as linked task** in the context menu or press **Ctrl+Shift+Y** (**⌘⇧Y** on macOS). Chrome lets you change this shortcut at `chrome://extensions/shortcuts`. Review the passage and source link, choose the Markdown note and optionally enter a context tag. A recognised message supplies its own permalink. You can also paste one.

Drafts stay in the browser profile through a restart. If Desktop is closed, reopen it and choose **Reconnect to Desktop**. **Save linked task** confirms the destination after the note has been written. **Discard** deletes the local draft.
