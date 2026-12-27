# When an addon's tab needs the user

A tab shows without being opened that something in it waits for the user. For every addon, in the window and on the phone, with the parts that the Agents tab has.

There are two marks, because they mean two things. A tab shows only one, and the number wins.

| Mark | Means | Example | Where |
|---|---|---|---|
| **A number** | An agent waits for an answer that is given in this tab | An agent asks to use a secret | the tab, the project and the computer |
| **A dot** | Something in this tab does not work until the user decides. Nobody waits now | "Is this your vault?" | only the tab |

- **The number** is the `.count` of the Agents tab, at the same place behind the name. It adds to the count of the project and of its computer. An agent that waits counts once there: if
  its CLI also shows a question, or if it waits in two tabs, it is still one.
- **The dot** is 8px, round, `--state-blocked`, 6px behind the name, in the middle of the line. It does not go up to the project: after an update every project with a vault would call for the
  user, and the numbers would lose their meaning.
- A long name is cut before the mark, never the mark.
- The mark goes when the matter is settled, not when the tab is opened. No blinking, no sound and no notification comes from it.
- The addon says it, the page draws it. The addon gives the number of waiting agents and one short text for the dot. An addon that is off or stopped has no mark.
- The title and the accessible name: "Secrets, 1 agent waits", "Secrets, 2 agents wait", or "Secrets: " and the addon's text, such as "Is this your vault?".

## Phone

- The same marks in the bar at the bottom. When a project opens, the bar scrolls so far that the first tab with a mark, other than the chosen one, is in sight. That happens once, also when the chosen tab leaves the sight. After that the chosen tab wins.
