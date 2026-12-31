# A web page that an addon of a connected computer asks to open

Nothing opens by itself: one line stands directly above the panel, window and phone. Not a dialog, because a page that asks again and again would lock the user in it.

```
Open downloads.example.com/path/to/a/file…          [ Open ] [ x ]
https://downloads.example.com/path/to/a/file?query=1
```

- "Open " and the host in `--text` at 650, then the rest of the address in `--muted`, cut at its end. The host is always in sight and has no "user@"; a host too long for the line is cut
  at its left, so the end of the domain stays.
- A press or tap on the address shows it whole under the line, wrapped and selectable; another one hides it.
- "Open" is a plain button, x is labelled "Do not open": 28px, 44px on touch. `--size-small`, 1px `--line` under the row.
- "Open" takes no press for 700ms after the address changes. A newer request replaces the line, and the line goes with the page.
- Panels of this computer and links in a chat open as before.
