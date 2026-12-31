// Runs after the addon's main.js and gives its mount() what the client offers: an action of its addon,
// with a JSON value that the action reads on stdin, the safe Markdown renderer of markdown.js, a URL
// for a file that the web view shows by itself, the file manager, the window's large picture, the browser and
// the page of another addon.
{
  const calls = new Map();
  let last = 0;

  // At most 6 run at the same time, and the others start in the order of the calls. Each one is a
  // program of the addon on the project's computer, and the client refuses a seventh. The answers
  // come in any order. The input is taken as it is at the call.
  const MOST = 6;
  let running = 0;
  const waiting = [];
  const start = () => {
    while (running < MOST && waiting.length) {
      running += 1;
      window.ipc.postMessage(waiting.shift());
    }
  };
  const runAction = (action, input = null) => {
    const call = ++last;
    waiting.push(JSON.stringify({ call, action: String(action), input: input ?? null }));
    return new Promise((resolve, reject) => {
      calls.set(call, { resolve, reject });
      start();
    });
  };

  window.sw8ActionDone = (call, ok, text) => {
    const asked = calls.get(call);
    calls.delete(call);
    running -= 1;
    start();
    if (ok) asked?.resolve(text);
    else asked?.reject(new Error(text));
  };

  // A URL for an img, a video, an audio or a frame of this page. The client reads the file with the
  // addon's action `part`, the only name it takes here, part by part: it adds `offset` to the input, and the action prints one line with
  // {"size", "next"}, then the base64 of the bytes from offset to next. `type` is the type of the
  // file: an image, a video, an audio or application/pdf.
  const partUrl = (action, input, type) => {
    const asked = JSON.stringify({ action: String(action), input, type: String(type) });
    const hex = Array.from(new TextEncoder().encode(asked), (byte) => byte.toString(16).padStart(2, "0")).join("");
    return new URL(`part/${hex}`, location.href).href;
  };

  // Shows a file of the project in the file manager, by its path in the project folder. An empty path is that
  // folder itself, also for `edit`. Only where
  // the client can: in a window, for a project on its own computer. There the client writes
  // `sw8Reveal`, the name of that entry, after the addon's main.js.
  const reveal = typeof sw8Reveal === "string"
    ? Object.assign((path) => window.ipc.postMessage(JSON.stringify({ reveal: String(path) })), { title: sw8Reveal })
    : undefined;

  // Opens a file or folder of the project in VS Code, by its path in the project folder. Only where `reveal` is,
  // and only when that computer has VS Code. The promise fails with the reason.
  const edits = new Map();
  const edit = typeof sw8Edit === "string"
    ? Object.assign((path) => {
      const call = ++last;
      window.ipc.postMessage(JSON.stringify({ call, edit: String(path) }));
      return new Promise((resolve, reject) => edits.set(call, { resolve, reject }));
    }, { title: sw8Edit })
    : undefined;
  window.sw8Edited = (call, problem) => {
    const { resolve, reject } = edits.get(call);
    edits.delete(call);
    if (problem === null) resolve();
    else reject(new Error(problem));
  };

  // Opens a picture large over the window. `url` is of `partUrl`. With `path`, as for `reveal`, the
  // picture can be shown in the file manager where `reveal` is.
  const picture = ({ url, name, path }) =>
    window.ipc.postMessage(JSON.stringify({ picture: String(url), name: String(name), path: path == null ? null : String(path) }));

  // Opens an https, http or mailto address in the browser or the mail program of the computer or phone that
  // the user sits at. Any other one does nothing.
  const browse = (url) => {
    try {
      window.ipc.postMessage(JSON.stringify({ browse: new URL(String(url)).href }));
    } catch {} // No address.
  };

  // Shows a file of the project on the page of another addon, which gets the path in `open(path)` of what its
  // `mount` returned. The promise gives false when the project does not have that page, and nothing happens.
  const asked = new Map();
  const openIn = typeof sw8Computer !== "undefined" ? undefined : (addon, path) => {
    const call = ++last;
    window.ipc.postMessage(JSON.stringify({ call, open_in: String(addon), path: String(path) }));
    return new Promise((resolve) => asked.set(call, resolve));
  };
  window.sw8Opened = (call, opens) => {
    asked.get(call)?.(opens);
    asked.delete(call);
  };

  // The page shows the computer and no project.
  const computer = typeof sw8Computer !== "undefined" || undefined;
  // Opens the window's form for a remote sw8shop. The promise ends when the form closes, paired or not.
  let paired = [];
  const pair = typeof sw8Pairs === "undefined" ? undefined : () => {
    window.ipc.postMessage(JSON.stringify({ pair: true }));
    return new Promise((resolve) => paired.push(resolve));
  };
  window.sw8Paired = () => {
    paired.forEach((resolve) => resolve());
    paired = [];
  };

  // Saves files of the project on the computer or phone that the user sits at: `{ name, files: [{ input, path,
  // size }] }`. The addon's action `part` reads each file with its `input`. `path` is `name` for one file, and in
  // a folder begins with `name/`. The client asks the user, shows how far it is and tells a failure.
  const download = typeof sw8Download === "undefined" ? undefined : (what) => {
    window.ipc.postMessage(JSON.stringify({ download: what }));
    return Promise.resolve();
  };

  const root = document.getElementById("root");
  let page;
  try {
    page = mount(root, { runAction, renderMarkdown: window.sw8Markdown, partUrl, reveal, edit, picture, browse, download, openIn, computer, pair });
  } catch (error) {
    root.textContent = `This addon's page did not start: ${error.message}`;
  }

  // Anybody can have written the path, so the page checks it.
  window.sw8Open = (path) => page?.open?.(path);
  if (typeof sw8Path === "string") window.sw8Open(sw8Path);

  // The client asks once, when the user leaves the page: null, or one last action to run.
  window.sw8Leave = () => {
    try {
      const last = page?.leave?.();
      return JSON.stringify(last ? { action: String(last.action), input: last.input ?? null } : null);
    } catch {
      return "null";
    }
  };
}
