// Native terminal input belongs to the program. Only mirror a visible echo of
// this client's own typing. Never use screen text as a message to send.
// `edited(text, target)`: the text of a target changed, also when it was sent.
// `save(target, revision, text)`: keeps the text for every client, and gives the message box of the daemon.
// Only for a target with `shared`, whose message box comes to `sync`.
function createComposer(root, { submit, direct, enter, edited, save, dictate, add, paste }) {
  root.classList.add("sw8-composer");
  root.innerHTML = `
    <div class="composer-card">
      <span class="composer-notice" role="status" hidden></span>
      <div class="composer-rows"></div>
      <div class="composer-files"></div>
      <div class="composer-line">
        <textarea class="composer-message" rows="1" aria-label="Message" autocomplete="off"
          autocapitalize="off" autocorrect="off" spellcheck="false" writingsuggestions="false"></textarea>
        <button type="button" class="composer-checked" hidden>The line is clear</button>
        <button type="button" class="composer-add" aria-label="Add files" title="Add files" hidden><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg></button>
        <button type="button" class="composer-mic" aria-label="Dictate" title="Dictate" hidden><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3"/></svg></button>
        <button type="button" class="composer-send">Send</button>
      </div>
    </div>`;
  const get = name => root.querySelector(".composer-" + name);
  const box = get("message"), send = get("send"), notice = get("notice"), checked = get("checked");
  const drafts = new Map();
  let target = null, draft = null, raw = false;
  let files = { count: 0, waits: "" }; // Those that go with the message. `waits`: why it cannot go yet.
  let cursor = null, columns = 0, echo = null, timeout;

  function resetEcho() {
    clearTimeout(timeout);
    timeout = null;
    echo = null;
  }

  function render() {
    root.hidden = !target;
    const editing = target?.canSend && !target.private && !draft.sending && !raw;
    const preview = echo?.visible || "";
    const text = !target || target.private ? "" : preview || draft.text;
    if (box.value !== text) {
      // A text that came at the end moves neither the caret nor the view.
      const { selectionStart, selectionEnd, scrollTop, value } = box;
      const atEnd = box.scrollHeight - scrollTop - box.clientHeight < 4;
      box.value = text;
      if (value && text.startsWith(value)) {
        box.setSelectionRange(selectionStart, selectionEnd);
        box.scrollTop = atEnd ? box.scrollHeight : scrollTop;
      }
    }
    box.readOnly = !editing;
    checked.hidden = !editing || !draft.unfinished;
    send.disabled = raw ? !preview || !!timeout || !enter : !editing || draft.unfinished || !!files.waits || !draft.text.trim() && !files.count;
    send.title = editing ? files.waits : "";
    notice.textContent = !target ? "" :
      !target.canSend ? target.reason || "This terminal is read-only." :
      target.private ? "Type private input in the terminal." :
      raw ? "" :
      draft.unfinished ? "Check the terminal for unsent text first." :
      draft.sending ? "Sending…" : draft.error;
    notice.hidden = !notice.textContent;
    // A hidden box measures 0, and it keeps its natural height then.
    box.style.height = "auto";
    if (box.scrollHeight) box.style.height = box.scrollHeight + "px";
  }

  async function commit() {
    if (send.disabled || !target) return;
    if (raw) {
      // The line already reached the terminal. Never paste it a second time.
      direct(true);
      enter();
      return;
    }
    const pending = draft, aim = target;
    pending.sending = true;
    pending.error = "";
    clearTimeout(pending.timer);
    render();
    try {
      // The daemon empties the box that this client knew, so it must know the last save.
      await pending.saving;
      await submit(pending.text, pending.known?.revision ?? null);
      pending.text = "";
      // Its next revision. The page can still show the box from before the send.
      if (pending.known) pending.known = { text: "", revision: pending.known.revision + 1 };
      edited?.("", aim);
    } catch (error) {
      pending.error = error?.message || "Delivery unknown. Check the terminal before sending again.";
    } finally {
      pending.sending = false;
      settle(pending, aim);
      if (pending === draft) render();
    }
  }

  // `it.known` is the box of the daemon that the text here was made from. Another client's text replaces
  // one that the user did not change here. What came at the end, a dictated text, comes to the end here too.
  function merge(it, base, box) {
    if (it.known && box.revision < it.known.revision) return;
    if (it.text === base) it.text = box.text;
    else if (box.text.startsWith(base)) {
      const more = box.text.slice(base.length);
      it.text += (it.text && more && !/\s$/.test(it.text) && !/^\s/.test(more) ? " " : "") + more;
    }
    it.known = { text: box.text, revision: box.revision };
  }

  // After a save or a send: what came meanwhile, and then what is not saved yet.
  function settle(it, aim) {
    const { later } = it;
    it.later = null;
    if (later) merge(it, it.known?.text ?? "", later);
    if (it.known && it.text !== it.known.text) keep(it, aim);
  }

  function keep(it, aim, wait = 500) {
    clearTimeout(it.timer);
    if (!aim?.shared || !it.known || it.saving || it.sending) return;
    it.timer = setTimeout(() => {
      const { text } = it;
      if (it.saving || it.sending || text === it.known.text) return;
      it.saving = save(aim, it.known.revision, text)
        // Refused or not answered: the next box that comes tells what the daemon has.
        .then((box) => merge(it, text, box), () => {})
        .finally(() => {
          it.saving = null;
          if (it.later || it.text !== text) settle(it, aim);
          if (it === draft) render();
        });
    }, wait);
  }

  function leaveDirect() {
    if (!raw) return;
    raw = false;
    resetEcho();
    direct(false);
    render();
  }

  // One short, contiguous, single-cell line only. A full repaint, cursor
  // movement, wrapping or hidden input cancels the mirror. An unconfirmed
  // character is never displayed or stored with the draft.
  function directEdit(complete, kind, more) {
    if (!raw || target.private) return;
    const start = !draft.unfinished;
    draft.unfinished = !complete;
    if (start && cursor) echo = { x: cursor[0], y: cursor[1], visible: "", expected: "" };
    if (!echo) return;
    const key = more?.key;
    const back = key?.text === "Backspace";
    const text = kind === "key" ? key.text : more?.text;
    if (complete || key?.alt || key?.ctrl || key?.meta || (back && !echo.expected) ||
        (!back && echo.x + echo.expected.length + text?.length >= columns) ||
        (!back && (!text || (key && text.length !== 1) || /[^\x20-\x7e\u00c0-\u017f]/.test(text)))) {
      resetEcho();
    } else {
      echo.expected = back ? echo.expected.slice(0, -1) : echo.expected + text;
      // Continued typing without any echo must not prolong the wait.
      timeout ??= setTimeout(() => { resetEcho(); render(); }, 650);
    }
    render();
  }

  function observe({ cursor: at, size, full, lines }) {
    cursor = at;
    columns = size.cols;
    if (!echo) return;
    const { x, y, expected } = echo;
    if (full || !at || at[1] !== y || at[0] < x || at[0] > x + expected.length ||
        (!timeout && at[0] !== x + expected.length)) {
      resetEcho();
    } else {
      const row = lines.find(([index]) => index === y);
      if (!row) return;
      const cells = Array(at[0] - x).fill(" ");
      for (const run of row[1]) {
        if (run.x >= at[0] || run.x + run.width <= x) continue;
        if (run.width !== run.text.length) { resetEcho(); return render(); }
        for (let i = Math.max(x, run.x); i < Math.min(at[0], run.x + run.width); ++i)
          cells[i - x] = run.text[i - run.x];
      }
      const shown = cells.join("");
      if (!expected.startsWith(shown)) resetEcho();
      else if (shown === expected) {
        clearTimeout(timeout);
        timeout = null;
        echo.visible = shown;
        draft.unfinished = !!shown;
      }
    }
    render();
  }

  box.onfocus = leaveDirect;
  box.oninput = () => {
    if (draft && !box.readOnly) {
      draft.text = box.value;
      draft.error = "";
      edited?.(draft.text, target);
      keep(draft, target);
    }
    render();
  };
  box.onkeydown = event => {
    if (event.key !== "Enter" || event.isComposing || event.keyCode === 229 || event.shiftKey) return;
    event.preventDefault();
    if (!event.repeat) commit();
  };
  send.onclick = () => {
    if (!raw) box.focus();
    commit();
  };
  get("mic").onclick = () => dictate();
  get("add").onclick = (event) => add(event);
  // With a text beside them, such as from a table, only the text is pasted.
  box.onpaste = (event) => {
    const { files, types } = event.clipboardData;
    if (get("add").hidden || !files.length || types.includes("text/plain")) return;
    event.preventDefault();
    paste([...files]);
  };
  checked.onclick = () => {
    draft.unfinished = false;
    render();
    box.focus();
  };
  render();

  return {
    setTarget(next) {
      const changed = next?.key !== target?.key;
      if (changed || next?.chat || !(next?.canSend || next?.canType)) {
        leaveDirect();
        cursor = null;
      } else if (!!target?.private !== !!next?.private) {
        resetEcho();
        cursor = null;
      }
      if (changed) {
        if (draft) keep(draft, target, 0);
        if (draft && !draft.known && !draft.offered && !draft.text && !draft.sending && !draft.unfinished) drafts.delete(target.key);
        draft = null;
        if (next) {
          draft = drafts.get(next.key) || { text: "", sending: false, error: "", unfinished: false };
          drafts.set(next.key, draft);
        }
      }
      // A chat has no terminal, so no line that could hold unsent text.
      if (next?.chat) draft.unfinished = false;
      // Once for each tab: a text that the user sent or removed does not come back.
      if (next?.offer && !draft.offered && !draft.text && !draft.sending && !draft.unfinished) {
        draft.text = next.offer;
        draft.offered = true;
      }
      target = next;
      render();
      // The user sent this text already, elsewhere. It goes once, as soon as the program takes input.
      if (next?.post && draft.offered && !draft.posted && draft.text === next.offer) {
        draft.posted = !send.disabled;
        if (draft.posted) commit();
      }
    },
    // The message box of the target, as the daemon has it now.
    sync(box) {
      if (!target?.shared) return;
      if (draft.saving || draft.sending) return void (draft.later = box);
      if (!draft.known) {
        // The first one: the user can have typed before it came. A first task that is offered was
        // changed or sent already when the daemon has a text.
        const typed = draft.offered && draft.text === target.offer ? "" : draft.text;
        if (!box.text) draft.known = { ...box, text: "" };
        else merge(draft, typed ? "" : draft.text, box);
      } else merge(draft, draft.known.text, box);
      keep(draft, target);
      render();
    },
    rows: get("rows"),
    files: get("files"),
    setFiles(next) {
      if (next.count === files.count && next.waits === files.waits) return;
      files = next;
      render();
    },
    showAdd(shown) {
      const changed = get("add").hidden === shown;
      get("add").hidden = !shown;
      if (changed) render();
    },
    // Beside Send, so the text has another width with it.
    showMic(shown, enabled, why) {
      const mic = get("mic"), changed = mic.hidden === shown;
      mic.hidden = !shown;
      mic.disabled = !enabled;
      mic.title = why ?? "Dictate";
      if (changed) render();
    },
    // At the caret, as words of their own.
    insert(text) {
      if (!draft || box.readOnly) return;
      const space = /\S$/.test(box.value.slice(0, box.selectionStart)) ? " " : "";
      box.setRangeText(space + text + " ", box.selectionStart, box.selectionEnd, "end");
      box.oninput();
      box.focus();
    },
    // Whether a message can be written now.
    takes() { return !!draft && !box.readOnly && !box.closest("[hidden]"); },
    // Selected text as a Markdown quote after what is there, with an empty line for the answer.
    quote(text) {
      const before = box.value.replace(/\n+$/, "");
      box.value = `${before}${before && "\n"}${text.replace(/^/gm, "> ")}\n\n`;
      box.setSelectionRange(box.value.length, box.value.length);
      box.oninput();
      box.focus();
    },
    focus() { leaveDirect(); if (!box.readOnly) box.focus(); },
    enterDirect() {
      if (target?.chat || !(target?.canSend || target?.canType) || draft.sending) return;
      raw = true;
      render();
      direct(true);
    },
    isDirect() { return raw; },
    leaveDirect, directEdit, observe,
  };
}
