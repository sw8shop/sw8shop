# Connecting a computer

Between two computers sw8shop uses the ssh that the user has set up, and changes nothing in it: no key, no password, no question about a fingerprint. If ssh does not work yet, the form says what is missing and how to set it up. A
phone has no ssh of its own, so it pairs with its own key.

NAME is the computer without the user name: "studio.local" for `anna@studio.local`. Only the commands have all of it.

## The window's form

```
Computer    [ anna@studio.local         ]
            A name, user@host or an alias of your SSH config

[Connect] [Cancel]

On your Tailscale network
  ...
```

- One field. A click on a found computer puts its name into it, with the cursor at the start, so a user name can go before it. It does not connect by itself.
- "Connect" is strong. While it works: "Connecting to NAME…", the field is disabled, "Cancel" works.
- It works: the form closes, and the computer's page opens.
- It does not: the guide below comes between the field and the buttons, and "Connect" becomes "Connect again". The field stays as it is. A change in it takes the guide away.

## What is missing

One case at a time. A sentence at 650 says what is missing, then at most three steps, then ssh's own words, small, in `--mono` and `--muted`, at most four lines high and then they scroll. Each command is one line that scrolls sideways, with "Copy". The commands fit this computer's system, and those for the other
one stand under "On a Mac" and "On Windows", because nobody knows yet what it is.

| Case | Sentence | Steps |
|---|---|---|
| `no_answer` | "NAME does not answer to ssh." | "Is it on, and is the name right?" Then **On a Mac:** "Turn on Remote Login in System Settings > General > Sharing." **On Windows:** the commands that install and start its ssh server, "in PowerShell, as administrator" |
| `host_key` | "This computer does not know NAME yet." | "Run this in a terminal here. ssh shows the key of NAME: answer yes only if it is your computer. More help shows how to compare it." `ssh NAME` |
| `host_key_changed`, a warning with the 3px edge in `--state-blocked` | "NAME has another key than before." | "It was set up anew, or it is another computer. Find out which before you go on." No command and no "Connect again" here, only "More help": the user must first know why |
| `login`, this computer has a key | "ssh cannot log in to NAME without a password." | "Run this in a terminal on NAME. It gives this computer, and every agent on it, a full login there." **On a Mac:** and **On Windows:** one command each, with this computer's public key already in it. The one for Windows says "For an administrator, in PowerShell with Run as administrator. It opens every administrator account there." After both, small: "Done that already? A key with a passphrase must be in your ssh agent." |
| `login`, it has none | "This computer has no ssh key yet." | "Make one, in a terminal here:" `ssh-keygen -t ed25519`. "Connect again" then leads to the row above |
| `not_installed` | "sw8shop is not installed on NAME." | "Run this in a terminal there:" the install command, for a Mac and for Windows |
| an error | the text of the error in `--state-error`, such as "This is this computer." or another computer than expected | none |

- Under the steps a plain link "More help" opens the guide on the website at that case: `https://sw8shop.com/docs/connect/#login`, with the name of the case as the anchor. An error has no link.
- sw8shop runs none of these commands and turns off no check of ssh.
- The CLI prints the same sentence and steps, and an agent may read them to help the user.

## The computer's page

- "Forget…" at the end of the page: "Forget NAME? It leaves this list. Your ssh login there stays." with "Forget" and "Keep".
- No row about access: sw8shop opened nothing. A lost connection shows the same case and steps as the form, with "Try again".

## Who can log in here

In Settings of "This computer", for the phones, and for the computers that got a login from sw8shop up to version 0.1.25.

```
Can log in here     iPhone                                [Remove…]
                    Controls sw8shop, since 4 May 2026
                    workshop                              [Remove…]
                    Full ssh access, from an earlier version of sw8shop
```

- Phones first, then computers, each by name. Without a name: "A phone" or "A computer". The small line is `--muted`, 2px under the name. Nobody: the row is absent.
- **Remove…** asks under its entry, with "Remove" strong and "Keep". A phone: "Remove its login? NAME can then no longer use sw8shop here." A computer: "Remove its login? NAME can then connect here only with an ssh login of its own. An ssh session
  that is open now can stay until it closes."
- After the update one notification tells once of the computers: "workshop can still log in to this computer with full ssh access." It opens this page. Nothing is removed by itself, because a connection may need it.
- On the page of another computer and on the phone the same list is called "Can log in there", for reading, with the small line "Remove one at that computer."

## The phone's sheet

- The list of computers and "Other host", then "User name there". No password at first.
- The footer of the user name's section, in the normal text color, says what opens, with the chosen name: "This phone gets control of sw8shop on NAME. Through its agents and terminals it can run commands and read and change files there."
  It is in sight before "Connect" can open anything.
- "Connect" in the bar. Then what is needed, one section at a time under the user name, scrolled into sight: "Is this your computer?", "Password" with the footer "Once, to add this phone's key. After that no
  password is needed." and the small button "No password there?", or "Run this in a terminal on NAME" with "Copy" and "Connect again".
- On the computer's page the phone has the row "Access": "This phone controls sw8shop there." with "Forget…". Connected, it takes the phone's key away there too: "Forget NAME? This phone can then no longer use sw8shop there." Not
  connected: "Forget NAME? It does not answer, so this phone's login stays there until you remove it at that computer."
