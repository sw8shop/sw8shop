# Search in Files and Notes

The same in both panels, window and phone. Colors and sizes are names from `app/ui/tokens.css`.

```
[ Project            Refresh ]        the panel's bar, as today; in Notes "New note"
[ Search files             x ]        "Search notes" in Notes
checkout.js  src/shop
  12  function checkout(cart) {
  48  // checkout with a saved card
  and 5 more
pay.md  notes
```

- A field directly under the bar of the list column, 8px at its sides: 30px, 44px on touch, `--field`, 1px `--edge`, `--r-control`. Placeholder and label:
  "Search files", "Search notes". The x stands inside the field at its right end and shows while it has text. Cmd+F in the panel puts the focus there.
- While it has text, the results stand in place of the tree or list. Cleared, by the x or Escape, that is as it was.
- Names (in Notes the title) and contents, without regard to case, no other options. Results while typing, from 2 characters. No button.
- One block per file or note: the name at 650, its folder `--muted` and cut; a note without ".md". Under it up to 3 lines with a match, each line once with all its matches marked, `--size-small`, cut at the
  end and starting near the match, the match at 650 on `--tab`. Files: the line's number in `--muted` before it, the line in `--mono`. Notes: no number, the
  normal font. More: "and 5 more", a press shows them. Order: matches in the name first, then by folder and name.
- Above the results, `--muted`: "Searching…" while it runs. After it, only if needed: "Nothing found." in Files, "No note matches “checkout”." in Notes; "Only the
  first 200 matches. Type more."; "Only the first 5000 files were searched." A failure: its reason in `--state-blocked`.
- A press on a line opens the file there; on the name, from the top. The chosen line has a `--tab` ground in the results.
- **Where a hit lands:** text in Files: the line a third from the top, its ground `--tab`. A rendered page (Markdown in Files, a note's Preview): the block with the match a third
  from the top, the whole block on `--tab`. A note opens in Preview, never in Edit, so that no keyboard comes up and nothing changes by chance. The mark stays until another
  file opens or the search is cleared. A file that is no text is found by its name only.
- **Phone:** the field and the results fill the list pane. A press gives the pane to the file, with the mark; the button for the list brings the same results back.
