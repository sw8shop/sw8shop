// Shared by the host page and every panel.
// Anybody can write the text, so nothing in it may act. This makes only the elements below, and all text
// goes in as text: HTML stays visible, a link opens nothing, and an image is only its name.
// With `image(path, alt)` the page shows the images of the computer: it gives an img, or null to keep the
// name. `path` is the file of the text, and an address is resolved from its folder and must stay inside the
// project. An absolute address goes to `image` as it is. The img takes the place of the name when it has
// loaded, so the page can also set its src later. Nothing loads from the internet, because that would tell a
// foreign server that somebody reads the text.
//
// With `link(target)` a click or Enter on a link asks the page to follow it. Then [[wiki links]] and plain web
// addresses are links too, and an address can have spaces. A target is one of:
//   { url }         http, https or mailto
//   { path, part }  a path in the project folder, and a heading of that file or ""
//   { part }        a heading of this text
//   { name, part }  the [[name]] of a file, or the end of its path
//   { bad }         an address that leaves the project or has another scheme
// With `wiki: false` a [[name]] stays text, for a text that is no note.
// A link to the web has the class `web` too. The picture ![[name]] asks `image(null, alt, name)`.
{
  const address = (inner) => String.raw`\(\s*(?:<[^<>\n]*>|(?:${inner})*)(?:\s+(?:"[^"\n]*"|'[^'\n]*'))?\s*\)`;
  const makeRule = (to, ...more) => new RegExp([
    String.raw`\\(?<escaped>[!-/:-@[-\x60{-~])`,
    "(?<!`)(?<ticks>`+)(?!`)(?<code>[^]*?[^`])\\k<ticks>(?!`)",
    ...more,
    String.raw`!\[(?<image>[^[\]]*)\](?<from>${to})`,
    String.raw`\[(?<link>(?:[^[\]]|!\[[^[\]]*\]${to})+)\](?<to>${to})`,
    String.raw`\*\*\*(?=[^\s*])(?<both>[^*]+)\*\*\*`,
    String.raw`\*\*(?=\S)(?<strong>(?:[^*]|\*(?!\*))+)\*\*`,
    String.raw`(?<![\p{L}\p{N}_])__(?=\S)(?<strong2>(?:[^_]|_(?!_))+)__(?![\p{L}\p{N}_])`,
    String.raw`\*(?=[^\s*])(?<em>(?:[^*]|\*\*[^*]+\*\*)+)\*`,
    String.raw`(?<![\p{L}\p{N}_])_(?=[^\s_])(?<em2>[^_]+)_(?![\p{L}\p{N}_])`,
    String.raw`~~(?=\S)(?<gone>[^~]+)~~`,
    String.raw`(?<hard> {2,}|\\)\n`,
  ].join("|"), "gu");
  const plainRule = makeRule(address(String.raw`[^()\s]|\([^()\s]*\)`));
  const makeLinkRule = (...more) => makeRule(
    address(String.raw`[^()\s]|\([^()\s]*\)|[ \t]+(?![\s"')])`),
    ...more,
    String.raw`<(?<angle>(?:https?:\/\/|mailto:)[^\s<>]+)>`,
    // Without the punctuation that ends the sentence.
    String.raw`(?<![\p{L}\p{N}_])(?<url>https?:\/\/(?:[^\s<>()[\]"'*]|\([^\s<>()]*\))*(?:[^\s<>()[\]"'*.,;:!?_~]|\([^\s<>()]*\)))`,
  );
  const linkRule = makeLinkRule(String.raw`(?<embed>!?)\[\[(?<wiki>[^[\]\n]+)\]\]`), webRule = makeLinkRule();

  // The address of `(address "title")`.
  const addressOf = (from) => {
    const text = from.slice(1, -1).trim();
    return text.match(/^<([^>]*)>/)?.[1] ?? text.replace(/\s+("[^"]*"|'[^']*')$/, "").replace(/\\([!-/:-@[-`{-~])/g, "$1");
  };
  const decode = (text) => {
    try {
      return decodeURIComponent(text);
    } catch {
      return text; // A name with a plain % in it.
    }
  };
  const isAbsolute = (path) => /^(\/|[a-z]:[\\/])/i.test(path);
  const hasScheme = (address) => /^[a-z][a-z\d+.-]+:/i.test(address);

  // The path of an address in the project folder, an absolute path, or null.
  function locate(address, path) {
    const to = decode(address.replace(/[?#].*$/, ""));
    if (isAbsolute(to)) return to;
    const names = path.split("/").slice(0, -1);
    for (const name of to.split("/")) {
      if (name === "..") {
        if (!names.length) return null;
        names.pop();
      } else if (name && name !== ".") names.push(name);
    }
    return names.join("/") || null;
  }

  // An address that starts with / is one from the project folder, as on GitHub.
  function targetOf(address, path) {
    if (/^(https?:\/\/|mailto:)/i.test(address)) return { url: address };
    if (address.startsWith("//")) return { url: `https:${address}` };
    const hash = address.indexOf("#");
    const part = hash < 0 ? "" : decode(address.slice(hash + 1));
    if (hash === 0) return { part };
    const at = hasScheme(address) ? null : address.startsWith("/") ? locate(address.replace(/^\/+/, ""), "") : locate(address, path);
    return at && !isAbsolute(at) ? { path: at, part } : { bad: address };
  }

  // `name#heading|text`. A table has the | as \|.
  function wikiOf(wiki) {
    const [, to, text] = wiki.match(/^(.*?)(?:\\?\|(.*))?$/);
    const [name, ...parts] = to.split("#").map((piece) => piece.trim());
    const part = parts.at(-1) ?? "";
    return { target: name ? { name, part } : { part }, text: text?.trim() || to.trim() };
  }

  window.sw8Markdown = (source, { path = "", image: show, link: follow, wiki: wikis = true } = {}) => {
    const make = (tag, ...children) => {
      const node = document.createElement(tag);
      node.append(...children);
      return node;
    };
    // Quotes and lists render by recursion, and a text can nest deep enough to overflow the stack.
    const DEEPEST = 12;
    // The rule can take time that grows with the square of a paragraph, so a longer one stays plain.
    const LONGEST = 20_000;

    // A link inside a link belongs to the outer one.
    function linkTo(target, title, linked, ...children) {
      const node = make("span", ...children);
      node.className = "link";
      node.title = title;
      if (!follow || linked) return node;
      if (target.url) node.classList.add("web");
      if (target.path) node.title = target.path;
      node.setAttribute("role", "link");
      node.tabIndex = 0;
      node.onclick = () => follow(target);
      node.onkeydown = (event) => {
        if (event.key === "Enter") follow(target);
      };
      return node;
    }

    // `img` takes the place of its name when it has loaded.
    function placed(img, name, title, linked) {
      const node = make("span", `Image: ${name}`);
      node.className = "image";
      node.title = title;
      if (!img) return node;
      // A click on a picture in a link belongs to the link.
      img.inert = linked;
      img.addEventListener("load", () => node.replaceWith(img));
      img.addEventListener("error", () => {
        node.textContent = `Image: ${name}, not found`;
        img.replaceWith(node);
      });
      return node;
    }

    function picture(alt, from, linked) {
      const title = from.slice(1, -1).trim(), address = addressOf(from);
      if (show && /^(https?:)?\/\//i.test(address)) {
        return linkTo(targetOf(address, path), title, linked, alt ? `${alt} (${address})` : address);
      }
      const at = show && !hasScheme(address) ? locate(address, path) : null;
      return placed(at && show(at, alt), alt || title, title, linked);
    }

    function wikiLink(wiki, embed, linked) {
      const { target, text: label } = wikiOf(wiki);
      // Obsidian writes the width of a picture there.
      const text = embed && /^\d+(x\d+)?$/.test(label) ? target.name : label;
      const img = embed && target.name ? show?.(null, text, target.name) : null;
      return img ? placed(img, text, wiki, linked) : linkTo(target, wiki, linked, text);
    }

    function inline(text, linked = false) {
      if (text.length > LONGEST) return [text];
      const out = [];
      let end = 0;
      for (const match of text.matchAll(!follow ? plainRule : wikis ? linkRule : webRule)) {
        const { escaped, code, image, from, link, to, both, strong, strong2, em, em2, gone, hard } = match.groups;
        const { embed, wiki, angle, url = angle } = match.groups;
        out.push(text.slice(end, match.index));
        end = match.index + match[0].length;
        if (escaped) out.push(escaped);
        else if (code !== undefined) out.push(make("code", code.replace(/\n/g, " ").replace(/^ (.*\S.*) $/, "$1")));
        else if (image !== undefined) out.push(picture(image, from, linked));
        else if (link) out.push(linkTo(targetOf(addressOf(to), path), to.slice(1, -1).trim(), linked, ...inline(link, true)));
        else if (wiki) out.push(wikiLink(wiki, embed, linked));
        else if (url) out.push(linkTo({ url }, url, linked, url));
        else if (both) out.push(make("strong", make("em", ...inline(both, linked))));
        else if (strong ?? strong2) out.push(make("strong", ...inline(strong ?? strong2, linked)));
        else if (em ?? em2) out.push(make("em", ...inline(em ?? em2, linked)));
        else if (gone) out.push(make("s", ...inline(gone, linked)));
        else if (hard) out.push(make("br"));
      }
      out.push(text.slice(end));
      return out;
    }

    const blank = (line) => !line.trim();
    const indent = (line) => {
      let wide = 0;
      for (const c of line) {
        if (c === " ") wide++;
        else if (c === "\t") wide += 4;
        else break;
      }
      return wide;
    };
    const strip = (line, wide) => {
      let at = 0;
      while (wide > 0 && (line[at] === " " || line[at] === "\t")) wide -= line[at++] === "\t" ? 4 : 1;
      return line.slice(at);
    };
    const fenceOf = (line) => line.match(/^ {0,3}(`{3,}(?=[^`]*$)|~{3,})/)?.[1];
    const headingOf = (line) => line.match(/^ {0,3}(#{1,6})(?=[ \t]|$)/);
    const isRule = (line) => /^ {0,3}([-*_])(?:[ \t]*\1){2,}[ \t]*$/.test(line);
    const isQuote = (line) => /^ {0,3}>/.test(line);
    const itemOf = (line) => isRule(line) ? null : line.match(/^([ \t]*)([-*+]|\d{1,9}[.)])(?=[ \t]|$)/);
    const starts = (line) => fenceOf(line) || headingOf(line) || isRule(line) || isQuote(line) || itemOf(line);
    const cells = (line) => line.trim().replace(/^\|/, "").replace(/(?<!\\)\|$/, "")
      .split(/(?<!\\)\|/).map((cell) => cell.trim().replaceAll("\\|", "|"));
    const isTable = (line, next) => line.includes("|") && !!next?.includes("-") &&
      cells(next).every((cell) => /^:?-+:?$/.test(cell)) && cells(next).length === cells(line).length;

    function blocks(lines, depth) {
      const out = [];
      for (let i = 0; i < lines.length;) {
        const line = lines[i];
        const fence = fenceOf(line), heading = headingOf(line), item = itemOf(line);
        if (blank(line)) i++;
        else if (fence) {
          const inside = [], wide = indent(line);
          for (i++; i < lines.length; i++) {
            const end = fenceOf(lines[i]);
            if (end?.startsWith(fence) && lines[i].trim() === end) break;
            inside.push(strip(lines[i], wide));
          }
          i++;
          out.push(make("pre", make("code", inside.join("\n"))));
        } else if (indent(line) >= 4 && !item) {
          const inside = [];
          for (; i < lines.length && (blank(lines[i]) || indent(lines[i]) >= 4); i++) inside.push(strip(lines[i], 4));
          out.push(make("pre", make("code", inside.join("\n").trimEnd())));
        } else if (heading) {
          const text = line.slice(heading[0].length).trim().replace(/(^|[ \t])#+$/, "");
          out.push(make(`h${heading[1].length}`, ...inline(text.trim())));
          i++;
        } else if (isRule(line)) {
          out.push(make("hr"));
          i++;
        } else if (isQuote(line) && depth < DEEPEST) {
          const inside = [];
          for (; i < lines.length && isQuote(lines[i]); i++) inside.push(lines[i].replace(/^ {0,3}> ?/, ""));
          out.push(make("blockquote", ...blocks(inside, depth + 1)));
        } else if (item && depth < DEEPEST) {
          const kind = item[2].at(-1), numbered = item[2].length > 1;
          const node = make(numbered ? "ol" : "ul");
          if (numbered) node.start = parseInt(item[2]);
          while (i < lines.length) {
            const next = itemOf(lines[i]);
            if (!next || next[2].at(-1) !== kind) break;
            const left = indent(lines[i]), mark = left + next[2].length;
            const inside = [lines[i].slice(next[0].length).replace(/^[ \t]/, "")];
            for (i++; i < lines.length; i++) {
              const child = lines[i];
              if (blank(child)) inside.push("");
              // Two spaces are enough below a number too, because many people write it like this.
              else if (indent(child) >= left + 2) inside.push(strip(child, mark + 1));
              else if (!blank(lines[i - 1]) && !starts(child)) inside.push(child);
              else break;
            }
            const task = inside[0].match(/^\[([ xX])\][ \t]/);
            if (task) inside[0] = inside[0].slice(4);
            const entry = make("li", ...blocks(inside, depth + 1));
            if (task) {
              const done = Object.assign(make("input"), { type: "checkbox", checked: task[1] !== " ", disabled: true });
              done.setAttribute("aria-label", "Task");
              entry.className = "task";
              entry.replaceChildren(done, make("div", ...entry.childNodes));
            }
            node.append(entry);
          }
          out.push(node);
        } else if (isTable(line, lines[i + 1])) {
          const row = (tag, text) => make("tr", ...cells(text).map((cell) => make(tag, ...inline(cell))));
          const body = make("tbody"), head = make("thead", row("th", line));
          for (i += 2; i < lines.length && !blank(lines[i]) && !starts(lines[i]); i++) body.append(row("td", lines[i]));
          const table = make("div", make("table", head, body));
          table.className = "table";
          out.push(table);
        } else {
          const text = [line.trimStart()];
          let level = 0;
          for (i++; i < lines.length && !blank(lines[i]); i++) {
            level = /^ {0,3}=+[ \t]*$/.test(lines[i]) ? 1 : /^ {0,3}-+[ \t]*$/.test(lines[i]) ? 2 : 0;
            if (level) { i++; break; }
            if (starts(lines[i]) && depth < DEEPEST) break;
            text.push(lines[i].trimStart());
          }
          out.push(make(level ? `h${level}` : "p", ...inline(text.join("\n").trimEnd())));
        }
      }
      return out;
    }

    const lines = source.replace(/^\ufeff/, "").replace(/\r\n?/g, "\n").split("\n");
    const page = document.createDocumentFragment();
    // The properties that some editors write at the top.
    const end = lines[0] === "---" ? lines.indexOf("---", 1) : -1;
    if (end > 0) page.append(make("pre", make("code", lines.splice(0, end + 1).slice(1, -1).join("\n"))));
    // Not `append(...blocks)`: a long text has more blocks than a call can have arguments.
    for (const block of blocks(lines, 0)) page.append(block);
    return page;
  };

  // The heading that `part` of a link names, or undefined. GitHub writes `my-heading`, and `my-heading-1` for
  // the second one, and Obsidian the text itself, so only letters and digits count.
  window.sw8Markdown.heading = (page, part) => {
    const key = (text) => text.toLowerCase().normalize("NFD").replace(/[^\p{L}\p{N}]/gu, "");
    const all = [...page.querySelectorAll("h1, h2, h3, h4, h5, h6")];
    const named = (text) => key(text) ? all.filter((heading) => key(heading.textContent) === key(text)) : [];
    const [, first, number] = part.match(/^(.*)-(\d+)$/) ?? [];
    return named(part)[0] ?? (first && named(first)[number]);
  };

  // Scrolls to a heading and marks it for a moment, because one near the end cannot reach the top.
  window.sw8Markdown.mark = (heading) => {
    heading.scrollIntoView();
    const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
    heading.animate(
      [{ backgroundColor: "var(--tab)" }, { backgroundColor: "transparent" }],
      { duration: 1500, easing: still ? "step-end" : "linear" },
    );
  };

  // The target of the link at the offset `at` of the Markdown `source`, the file `path`, or null.
  window.sw8Markdown.linkAt = (source, at, path) => {
    const start = source.lastIndexOf("\n", at - 1) + 1;
    const find = (text, at) => {
      for (const match of text.matchAll(linkRule)) {
        if (at < match.index || at > match.index + match[0].length) continue;
        const { from, to = from, wiki, angle, url = angle, both, strong, strong2, em, em2, gone } = match.groups;
        if (to) return targetOf(addressOf(to), path);
        if (wiki) return wikiOf(wiki).target;
        if (url) return { url };
        const inner = both ?? strong ?? strong2 ?? em ?? em2 ?? gone;
        if (inner) return find(inner, at - match.index - match[0].indexOf(inner));
      }
      return null;
    };
    return find(source.slice(start).split("\n", 1)[0], at - start);
  };
}
