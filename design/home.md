# The home page of sw8shop.com

For a visitor who has code and uses one coding agent already. In this order: what it is, "does it take my project", why the team stays, where else I reach it. The page stays at most 3600px high at 1080px width.

| Part | Heading | What it answers |
|---|---|---|
| 1 | "Your project folder keeps its agents." | what it is, with the install commands and the window, as it is |
| 2 | "Start with the project you have" | can I use it today |
| 3 | "The team is part of the project" | why it is different |
| 4 | "Your agents on your phone" | can I leave the desk |
| 5 | "All your computers in one window" | does it grow with me |
| 6 | "Try it on a project" | the commands again, as it is |

What goes: the tall picture of the proposal, the part "One prompt sets up the whole project" (part 2 says it), and the list "Move it, Copy it, Delete it". `.part` has `padding-top: clamp(3.5rem, 7vw, 5.5rem)`.

All pictures are drawn from `app/ui` at 2x with the made-up project storefront and its agents lead, cart, checkout and reviewer. A border of 1px `--edge`, 14px round, no shadow, no hands and no device frame.

## 2. Start with the project you have

Full width: heading and text above, at most 40rem wide, the picture under it.

> Give the setup agent your folder and say what you want. It reads the project and proposes a team: who owns what, the rules and the first task. Your files stay where they are, and nothing changes before you approve.
>
> No project yet? Say what you want to build.

**Picture,** 1180 x 640: the screen of a new project. At the left the chat: "~/code/storefront. Turn this into a sw8shop project." and a short answer: "I read it. The cart and the checkout are two separate parts with their own tests, so I propose one agent for each." At the
right the proposal with "Existing folder", the four agents with what they own, the first task, and its button. Cut at the bottom only between two parts. **Narrow:** the same moment at 390px, the message and the top of the proposal.

## 3. The team is part of the project

As it is, with the tree at the right. The text gets shorter:

> Usually the code is in one place and the chats of your agents are in another, tied to one computer. Here they share a folder. Move it, and the agents go on in the same conversations. Copy it, and you get a second team that knows everything so far.

## 4. Your agents on your phone

Two columns, the text at the left, two phones at the right, each half of the column with 16px between them, 36px round.

> The iPhone app shows the same projects and the same chats. Read what an agent did, answer its question, give it the next task.
>
> **Or call it.** Talk the work through while it goes on, from the phone or at the computer.

**Pictures,** each 390 x 844: the chat of cart with its question, and the call screen, "cart speaks · 4:12". On a narrow screen only the call, because the chat stands at the top of the page already.

**The place for the app,** under the text, always one line high:

- Now: "iPhone app: open test in preparation", `.fine`, no button and no link. Nothing looks as if it could be pressed.
- With the link: a button in the look of `.command button` on `--night`, "Get the iPhone app", and beside it `.fine` "Open test on TestFlight. Set up your computer first." It stands only here and not in the install box at the top, because the app does nothing without a computer.

## 5. All your computers in one window

Two columns, the text at the left.

> A Mac in the office, a Windows laptop at home: their projects stand beside those of this computer, and their agents work on when you close the window. sw8shop connects over your own ssh, away from home through Tailscale.

**Picture,** 700 x 560: the window with the sidebar in full. This computer with storefront, "studio" with the project api and an agent that works, "laptop" with the project website and an agent that needs an answer. The chat of the agent on studio is open. No address and no real
name of a computer. **Narrow:** the list at 390px, cut after the third computer.
