# Notes: a notes folder that is a link

Until the user accepts where the link leads, the panel shows no notes. Window and phone.

```
The notes folder is a link to
/Users/me/Documents/vault/shop
Notes are read and changed there.

[ Use this folder ]
```

- It stands in the list column in place of the rows, 16px at its sides, 12px from the top. "New note" and the search field are absent, and the other side stays
  empty. On the phone it fills the screen above the bar.
- The first line and the last are `--text`. The path is the real target in `--mono` `--size-small`, on its own line, whole: it wraps anywhere and is never cut,
  because the user decides by it. It can be selected.
- The button is plain with a 1px `--edge`, as wide as its text, 30px, 44px on touch, 12px under the text. There is no second button: not pressing it is the no.
- After a press the list is as always. A refusal stands under the button in `--state-blocked`.
- The link later leads elsewhere: the same, and the first line is "The notes folder now links to".
