// Writes every HTML page of the site: `node website/pages.mjs`. Edit the pages here and in text/, not in their HTML.
// The published site gets only the output, not this file and text/.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";

process.chdir(import.meta.dirname);
const logo = readFileSync("../brand/logo.svg", "utf8").trim();

const installCommands = `<div class="commands"><div class="command"><span class="os">macOS</span><code>curl -fsSL https://sw8shop.com/install | sh</code></div>
<div class="command"><span class="os">Windows</span><code>irm https://sw8shop.com/install.ps1 | iex</code></div></div>`;

function page(path, title, description, body) {
  const inDocs = path.startsWith("docs/"), inInstall = path === "docs/install/";
  const current = (yes) => yes ? ' aria-current="true"' : "";
  mkdirSync(`./${path}`, { recursive: true });
  writeFileSync(`./${path}index.html`, `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${title}</title>
<meta name="description" content="${description}">
<link rel="canonical" href="https://sw8shop.com/${path}">
<meta property="og:title" content="${title}">
<meta property="og:description" content="${description}">
<meta property="og:site_name" content="sw8shop">
<meta property="og:type" content="website">
<meta property="og:url" content="https://sw8shop.com/${path}">
<meta property="og:image" content="https://sw8shop.com/images/share.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="sw8shop. Your project folder keeps its agents.">
<meta name="twitter:card" content="summary_large_image">
<meta name="theme-color" content="#f7eedd">
<link rel="icon" href="/images/favicon.svg" type="image/svg+xml">
<link rel="preload" href="/fonts/tektur-latin-600.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/style.css">
</head>
<body>
<a class="skip" href="#main">Skip to content</a>
<header class="top wrap">
  <a class="logo" href="/" aria-label="sw8shop home">${logo}</a>
  <nav aria-label="Main"><a href="/docs/"${current(inDocs && !inInstall)}>Docs</a> <a href="/docs/install/"${current(inInstall)}>Install</a></nav>
</header>
${body}
<footer><div class="wrap">sw8shop <a href="/privacy/">Privacy</a></div></footer>
<script src="/site.js"></script>
</body>
</html>
`);
}

const docsPages = [
  { path: "docs/", text: "start", name: "Getting started", description: "Install sw8shop, create a project and give its agents their first task." },
  { path: "docs/install/", text: "install", name: "Installation", description: "Supported systems, what the sw8shop installer does and where it puts files." },
  { path: "docs/projects/", text: "projects", name: "Projects and agents", description: "How a sw8shop project keeps its agents, and how to add, start, stop, move and delete them." },
  { path: "docs/import/", text: "import", name: "Import agents", description: "Continue your Claude Code, Codex and Antigravity conversations as sw8shop agents." },
  { path: "docs/chat/", text: "chat", name: "Chat, terminal and calls", description: "Write to an agent, send files, answer its questions, use its terminal and call it." },
  { path: "docs/permissions/", text: "permissions", name: "Permissions", description: "What an agent may do in sw8shop, when it asks you and what it can reach." },
  { path: "docs/connect/", text: "connect", name: "Connect a computer", description: "Use the sw8shop of another computer over your own ssh, step by step for macOS and Windows." },
  { path: "docs/iphone/", text: "iphone", name: "iPhone", description: "How the sw8shop iPhone app connects to your computers." },
  { path: "docs/addons/", text: "addons", name: "Addons", description: "Official sw8shop addons and how a project uses them." },
  { path: "docs/addons/claude-code/", text: "claude-code", name: "Claude Code", addon: true, description: "The official Claude Code addon for sw8shop." },
  { path: "docs/addons/codex/", text: "codex", name: "Codex", addon: true, description: "The official Codex addon for sw8shop." },
  { path: "docs/addons/antigravity/", text: "antigravity", name: "Antigravity", addon: true, description: "The official Antigravity addon for sw8shop." },
  { path: "docs/addons/files/", text: "files", name: "Files", addon: true, description: "The official Files addon for sw8shop." },
  { path: "docs/addons/notes/", text: "notes", name: "Notes", addon: true, description: "The official Notes addon for sw8shop." },
  { path: "docs/addons/machines/", text: "machines", name: "Machine store", addon: true, description: "The official Machine store addon for sw8shop." },
  { path: "docs/addons/dictation/", text: "dictation", name: "Dictation", addon: true, description: "The official Dictation addon for sw8shop." },
  // These need the public repositories: OPEN=1 node pages.mjs, on the day they open.
  ...(process.env.OPEN ? [
    { path: "docs/addons/build/", text: "build-addon", name: "Build an addon", addon: true, description: "Build an official sw8shop addon from its source and install your build." },
    { path: "docs/addons/write/", text: "write", name: "Write an addon", addon: true, description: "Write your own sw8shop addon, from the template to a working tab." },
  ] : []),
  ...(process.env.OPEN ? [{ path: "docs/build/", text: "build", name: "Build from source", description: "Build sw8shop and its iPhone app from the source, on macOS and Windows." }] : []),
  { path: "docs/commands/", text: "commands", name: "Commands", description: "Every sw8shop command with an example." },
  { path: "docs/update/", text: "update", name: "Update and remove", description: "Update sw8shop, its addons and the agents' programs, and uninstall sw8shop." },
  { path: "docs/help/", text: "help", name: "When something does not work", description: "Common problems with sw8shop and what to do." },
  { path: "docs/security/", text: "security", name: "Security and privacy", description: "Who can reach sw8shop, what stays on your computer and what leaves it." },
];

// text/NAME.html is the text of a page. In it, <install> is the box with the install commands, <copy> a command with
// a Copy button, and <pre> a terminal.
function doc({ path, text, name, description }) {
  const html = readFileSync(`text/${text}.html`, "utf8").trim()
    .replace("<install>", () => installCommands)
    // <open> is the text from the day on which the repositories are public, <closed> the text until then.
    .replace(process.env.OPEN ? /<closed>[\s\S]*?<\/closed>\n?/g : /\n?<open>[\s\S]*?<\/open>/g, "")
    .replace(/<\/?(open|closed)>/g, "")
    .replace(/(<copy>.*<\/copy>\n?)+/g, (run) => `<div class="commands">${run.trimEnd().replaceAll("<copy>", '<div class="command"><code>').replaceAll("</copy>", "</code></div>")}</div>\n`)
    .replaceAll("<pre>", '<pre class="terminal" tabindex="0">')
    .replaceAll("<table>", '<div class="table"><table>').replaceAll("</table>", "</table></div>");
  const next = docsPages[docsPages.findIndex((page) => page.path === path) + 1];
  const links = docsPages.map((page) =>
    `    <li><a${page.addon ? ' class="sub"' : ""} href="/${page.path}"${page.path === path ? ' aria-current="page"' : ""}>${page.name}</a></li>`);
  page(path, `${name} · sw8shop docs`, description, `<div class="docs wrap">
  <nav aria-label="Docs"><ul>
${links.join("\n")}
  </ul></nav>
  <main id="main"><article>
<h1>${name}</h1>
${html}${next ? `\n<p class="next">Next: <a href="/${next.path}">${next.name}</a></p>` : ""}
  </article></main>
</div>`);
}

page("", "sw8shop: your project folder keeps its agents", "sw8shop stores a project's coding agents, their roles and their conversations in the project folder. Move the folder to another Mac and they continue there.", `<main id="main">
  <div class="hero wrap">
    <h1>Your project folder keeps its agents.</h1>
    <p class="lead">sw8shop stores your coding agents, their roles and their conversations next to your code. Move the folder to another Mac and the whole team continues there.</p>
    ${installCommands}
    <p class="fine">For Macs with Apple silicon and Windows 11 on x64. Works with your own Claude Code, Codex and Antigravity.</p>
  </div>
  <div class="wrap">
    <picture class="shot">
      <source media="(max-width: 40rem)" srcset="/images/chat.png" width="780" height="1688">
      <img src="/images/window.png" width="2360" height="1520" alt="The project storefront in sw8shop, with four agents. The chat of the agent cart shows its code change, a message from the reviewer, and a question: may it run the cart tests?">
    </picture>
  </div>

  <section class="part wrap" aria-labelledby="existing">
    <div>
      <h2 id="existing">Start with the project you have</h2>
      <p>Give the setup agent your folder and say what you want. It reads the project and proposes a team: who owns what, the rules and the first task. Your files stay where they are, and nothing changes before you approve.</p>
      <p>If you have no project yet, say what you want to build.</p>
    </div>
    <picture class="shot">
      <source media="(max-width: 40rem)" srcset="/images/existing-phone.png" width="702" height="1296">
      <img src="/images/existing.png" width="2360" height="1520" loading="lazy" alt="A chat with the setup agent. The user named the folder ~/code/storefront and asked to turn it into a sw8shop project. Beside the chat is the proposal: the existing folder, the changed file AGENTS.md, and the agents lead, cart, checkout and reviewer with what each one owns.">
    </picture>
  </section>

  <section class="part split wrap" aria-labelledby="folder">
    <div>
      <h2 id="folder">The team is part of the project</h2>
      <p>Usually the code is in one place and the chats of your agents are in another, tied to one computer. In sw8shop they share a folder. Move it to another Mac, and the agents continue the same conversations. Copy it, and you get a second team that knows everything so far.</p>
    </div>
    <div class="tree" role="img" aria-label="The folder storefront contains src, tests and .sw8shop. The .sw8shop folder holds the agents lead, cart, checkout and reviewer with their roles, their conversations, and the project's addons and settings.">
      <b>storefront/</b>
      <ul>
        <li>src/</li>
        <li>tests/</li>
        <li class="kept"><b>.sw8shop/</b>
          <ul>
            <li>agents <small>lead, cart, checkout, reviewer</small></li>
            <li>conversations <small>everything they said and did</small></li>
            <li>addons and settings <small>for this project only</small></li>
          </ul>
        </li>
      </ul>
    </div>
  </section>

  <section class="part split wrap" aria-labelledby="phone">
    <div>
      <h2 id="phone">Your agents on your phone</h2>
      <p>The iPhone app shows the same projects and the same chats. Read what an agent did, answer its question and give it the next task.</p>
      <p><b>You can also call an agent.</b> Talk about the work while it continues, from the phone or at the computer. Codex agents have their own voice. The Dictation addon gives a voice to the others.</p>
      <p class="fine">iPhone app: open test in preparation</p>
    </div>
    <div class="phones">
      <img src="/images/chat.png" width="780" height="1688" loading="lazy" alt="The chat of the agent cart on the iPhone, with its code change and a question: may it run the cart tests?">
      <img src="/images/call.png" width="780" height="1688" loading="lazy" alt="A call with the agent cart on the iPhone. It speaks while it runs the cart tests. Below are the keys Mute, Hang up and Speaker.">
    </div>
  </section>

  <section class="part split wrap" aria-labelledby="computers">
    <div>
      <h2 id="computers">All your computers in one window</h2>
      <p>Connect a Mac in the office or a Windows laptop at home. Their projects show beside those of this computer, and their agents continue when you close the window.</p>
      <p>sw8shop connects over your own <code>ssh</code>. If your computers are in a Tailscale network, sw8shop finds them there, and the connection also works away from home.</p>
      <p><a href="/docs/connect/">Connect a computer</a></p>
    </div>
    <picture class="shot">
      <source media="(max-width: 40rem)" srcset="/images/computers-phone.png" width="780" height="1688">
      <img src="/images/computers.png" width="1400" height="1280" loading="lazy" alt="The sidebar of sw8shop lists This computer, studio and laptop, each with a project and its agents. The chat of the agent server on studio is open. The project website on laptop needs an answer.">
    </picture>
  </section>

  <section class="last" aria-labelledby="install">
    <div class="wrap">
      <h2 id="install">Try it on a project</h2>
      ${installCommands}
      <p><a href="/docs/">Getting started</a></p>
    </div>
  </section>
</main>`);

for (const page of docsPages) doc(page);

// At each change of /privacy: the date of "Last changed".
page("privacy/", "Privacy · sw8shop", "What sw8shop and its iPhone app keep, where it goes and how to delete it.", `<main id="main" class="wrap"><article class="plain">
<h1>Privacy</h1>
<p class="lead">sw8shop runs on your own computers. There is no sw8shop account and no sw8shop server that gets your messages, files or voice. sw8shop has no ads, no analytics and no tracking.</p>
<p>This page is for the sw8shop app on iPhone, for sw8shop on Mac and Windows, and for this website.</p>

<h2>Where your messages go</h2>
<p>You write to an agent. The message goes to your computer, where the agent runs. The agent's program then sends it to the company behind the agent, under your own account there:</p>
<ul>
<li><b>Claude Code:</b> Anthropic (<a href="https://www.anthropic.com/legal/privacy">privacy policy</a>)</li>
<li><b>Codex:</b> OpenAI (<a href="https://openai.com/policies/privacy-policy/">privacy policy</a>)</li>
<li><b>Antigravity:</b> Google (<a href="https://policies.google.com/privacy">privacy policy</a>)</li>
</ul>
<p>With your message goes what the agent needs for its answer: the conversation so far, files that you attach, and the files, commands and results that the agent works with. If you set another provider in the agent's program, it goes to that provider.</p>
<p>That company uses and keeps the data under its own policy and your settings there. sw8shop cannot change or delete what it has.</p>

<h2>Your voice</h2>
<ul>
<li><b>Dictation:</b> your computer turns the recording into text. The sound goes only between your own devices.</li>
<li><b>A call with a Codex agent, in Codex's own voice:</b> the sound goes straight from your phone or computer to OpenAI, which also sees your IP address. OpenAI also gets the names of the agent and the project, a part of the project's instructions and the latest messages of the chat.</li>
<li><b>A call through the Dictation addon:</b> the sound goes only between your own devices. Your computer turns it into text and makes the agent's voice.</li>
</ul>
<p>The text of a call, and a dictated text that you send, are messages to the agent. They go to its company as described above.</p>
<p>sw8shop does not record calls. What you ask an agent in a call stays as text in its conversation. A dictation recording is deleted when its text is in the message box. If that fails, the recording stays on your phone or computer so that you can try again, until it works or you discard it.</p>

<h2>What the iPhone app keeps</h2>
<ul>
<li>The addresses, user names and host keys of your computers, and the app's settings.</li>
<li>The names of agents that you called, so that you can call them again from Recents.</li>
<li>An SSH key in the iPhone's Keychain. It lets the phone into your computers and does not move to another device with a backup.</li>
<li>For a short time, a dictation recording and the pictures of notifications.</li>
</ul>
<p>The addresses, the names and the settings stay until you delete the app, also after you forget a computer in it. The app does not store your chats or files. It reads them from your computer. The list and the settings can be in your iPhone's backup.</p>
<p>The app asks for the <b>microphone</b> for dictation and calls, for the <b>local network</b> to find and reach your computers, and for <b>notifications</b> to tell you when an agent needs you.</p>
<p>The app gets only the photos and files that you choose. A photo can contain the place where you took it. iOS shows this when you choose the photo, and you can turn it off there. When you save a picture from a chat, the app asks to <b>add to your photos</b>. With that it can only add pictures, not see yours.</p>
<p>If you share analytics with app developers in the iPhone's settings, or test the app with TestFlight, Apple gives the developer crash reports, and with TestFlight also the feedback that you send. They are used only to repair and improve the app.</p>

<h2>What your computer keeps</h2>
<ul>
<li><b>The project folder:</b> your files, and in its hidden folder <code>.sw8shop</code> the agents' settings and conversations, notes, and copies of the files that you send from your phone or another computer.</li>
<li><b>The hidden folder <code>.sw8shop</code> in your home folder:</b> the list of projects and computers, messages that you have not sent, waiting notifications, recordings that are not text yet, addons, voice models and logs.</li>
<li><b>The hidden folder <code>.ssh</code> in your home folder:</b> the keys of the phones and computers that you let in.</li>
<li><b>The agents' own programs</b> keep their logins and data in their own folders. Codex, for example, keeps a list with the title and first message of each conversation in <code>.codex</code>. Antigravity keeps the conversations of its agents in its own folder, and the project folder has a copy.</li>
</ul>
<p>All of it stays until you delete it.</p>

<h2>Other connections</h2>
<p>These requests carry no name and nothing from your projects. As with every download, the other side sees your IP address and which file you ask for.</p>
<ul>
<li><b>sw8shop.com</b> for updates and official addons: when you ask for them, and by itself when sw8shop starts and once a day, to see if there is a new version. You cannot turn this off. It installs nothing without your click, unless you turn on automatic updates. This website is hosted by GitHub (<a href="https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement">privacy statement</a>). It sets no cookies.</li>
<li><b>Anthropic, npm, Homebrew, GitHub or Google</b> to see if a newer version of an agent's program is out.</li>
<li><b>Hugging Face</b> for the voice models, and for the voice Supertonic 3 also <b>GitHub</b>, only when you press the download button.</li>
</ul>
<p>On your local network, sw8shop shows the name of your computer and a random number, so that your other computers find it. The agents' own programs make more connections, which their companies describe.</p>

<h2>Delete everything</h2>
<ol>
<li><b>Computers:</b> in sw8shop, forget the other computers that you added. Your own <code>ssh</code> logins there stay. <a href="/docs/connect/">Connect a computer</a> says how to end them.</li>
<li><b>iPhone:</b> forget your computers in the app, then delete the app. Delete its calls in Recents too. The app's SSH key can stay in the iPhone's Keychain, where no other app can read it. A new install replaces it, and it opens nothing after the next step.</li>
<li><b>Logins on each computer:</b> in the <b>Settings</b> of <b>This computer</b>, remove each phone and computer under <b>Can log in here</b>. Then look for lines with <code>sw8shop:</code> in <code>.ssh/authorized_keys</code> and delete those that are left. If you are an administrator on Windows, the file is <code>%ProgramData%\\ssh\\administrators_authorized_keys</code>.</li>
<li><b>sw8shop:</b> <a href="/docs/update/#uninstall">uninstall it</a>, then delete the folder <code>.sw8shop</code> in your home folder. This also deletes the voice models. On a Mac, also delete <code>~/Library/WebKit/sw8shop</code> and <code>~/Library/Caches/sw8shop</code>, where the window keeps its web data.</li>
<li><b>Projects:</b> delete the folder <code>.sw8shop</code> in each project folder. This deletes the agents' conversations there. Those of Antigravity also stay in <code>.gemini/antigravity-cli</code> in your home folder, until you delete them there.</li>
<li><b>The companies:</b> delete your conversations or your account at Anthropic, OpenAI or Google, and the data of their programs on your computer.</li>
</ol>

<h2>Change your mind</h2>
<p>You can stop at any time. Forget your computers in the app, then it connects to nobody. Or delete the app. Turn off the microphone, the local network or notifications in the iPhone's Settings. Agents on your computer go on until you stop them there.</p>

<h2>Contact</h2>
<p>sw8shop, <a href="mailto:privacy@sw8shop.com">privacy@sw8shop.com</a></p>
<p class="fine">Last changed: 27 December 2026</p>
</article></main>`);
// The App Store's support address. The app asks for a matching version on both sides.
page("support/", "Support · sw8shop", "Help with sw8shop and its iPhone app, and how to reach us.", `<main id="main" class="wrap"><article class="plain">
<h1>Support</h1>
<p>Write to <a href="mailto:privacy@sw8shop.com">privacy@sw8shop.com</a>. Include your sw8shop version, your system, what you did and what happened. Do not include passwords, keys or private conversations. The <a href="/docs/help/">help page</a> and the <a href="/docs/">documentation</a> answer more questions.</p>

<h2>Install sw8shop on your computer</h2>
<p>The iPhone app works with sw8shop on your own computer. sw8shop runs on macOS with Apple silicon and on Windows. Install it there:</p>
${installCommands}
<p><a href="/docs/install/">Install</a> has the details.</p>

<h2>Turn on SSH on the Mac</h2>
<p>The app reaches your computer over SSH. On the Mac, open System Settings &gt; General &gt; Sharing and turn on <b>Remote Login</b>. The iPhone must be in the same network, or use a VPN such as Tailscale. For Windows, see <a href="/docs/iphone/#ssh">Turn on SSH</a>.</p>

<h2>Connect the app</h2>
<p>In the app, tap <b>Add a remote sw8shop…</b>, choose your computer and enter your user name there. For answers, an agent needs your own account with its company, for example Anthropic or OpenAI, and its program on the computer.</p>

<h2>The app says that one side is older</h2>
<ul>
<li><b>sw8shop on the computer is older than on this device.</b> Update it on the computer. In the app on the computer, or in a terminal with <code>sw8shop update</code>.</li>
<li><b>sw8shop on this device is older than on the computer.</b> Update the iPhone app where you got it.</li>
</ul>

<h2>Forget a computer</h2>
<p>In the app, open the <b>Settings</b> of the computer and choose <b>Forget…</b>. If the computer does not answer, the login of the phone stays there. Then open sw8shop on that computer and remove the phone under <b>Can log in here</b> in the <b>Settings</b> of <b>This computer</b>.</p>
</article></main>`);
