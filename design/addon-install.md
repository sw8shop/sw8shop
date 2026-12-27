# An addon that is not from sw8shop

Before such an addon is installed from a folder, the user agrees once. The question opens after the folder was chosen, directly under the addon's row, in the place of "Install…", with the 3px edge in `--state-blocked`.

```
| Install Boards 1.2.0?
| This addon is not from sw8shop. It runs on this computer with all your rights.
| /Users/anna/Downloads/boards
| [Install] [Cancel]
```

- The first line at 650, with the name and the version that the package gives itself. The sentence in `--text`, `--size-small`. The folder in `--mono`, small and `--muted`, and it wraps, because its end says most.
- An addon with the same id is installed: one more line between the sentence and the folder, in `--state-blocked`: "It takes the place of Notes 0.1.15 in every project." If that one is from sw8shop: "It takes the place of the official Notes 0.1.15 in every project."
- "Install" and "Cancel" are both plain, 8px apart, 44px high on touch. "Cancel" has the first focus, and Escape is Cancel. No box "Do not ask again".
- An official name in a package from a folder changes nothing: the question comes for everything whose content is not in the signed list.
- **When it asks:** for each content once. The same content again does not ask. A new version is new code and asks again.
- What is in the folder changed between the question and the yes: it is not installed, and the question comes again with the new facts.
- While it installs: "Installing…", both buttons are disabled. A failure stands under them in `--state-error`.
- After it, the addon stands under "3rd party", as every other one.

## The CLI

The same lines, then "Install? [y/N]". A flag for scripts agrees. An agent cannot: "Only the user can install an addon that is not from sw8shop, because it runs with all their rights. Ask the user to run this in a terminal of their own:", then
the command.
