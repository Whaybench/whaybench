# Security

What Whaybench trusts, what it keeps on your computer, what goes over the network, and how a Briefsafe is kept
apart. To report a vulnerability, see the [security policy](../SECURITY.md).

## What Whaybench trusts

Whaybench runs on your computer within the boundary of your user account, and so do the agents in its tabs. Each agent
follows its own permission settings. Whaybench does not set Codex's sandbox: it comes from the Codex settings in
Whaybench's data folder (`codex/config.toml`), and in a folder Codex has not been told to trust it is read-only. Check
what an agent wants to run before you allow it.

Whaybench keeps its data readable by your account only. It marks text that one conversation sends to another, and does
not deliver such text when it starts with `/` or `!`.

Pages are shown by WebKitGTK and Firefox. Whaybench does not check pages, files or links for harmful content.

## What goes over the network

Whaybench has no server, no account and no telemetry.

| What | When |
|---|---|
| Release check | An installed release asks GitHub for the latest one. Nothing of yours is in the request |
| Release download | From GitHub, by itself unless you clear **Download new releases automatically** in **Settings → Preferences…** |
| Your agent | As when you use it by itself: its model, and the tools you allow |
| A map style that needs more than the map holds | A small Claude model fills it in once, from the map and the recent conversation. Not for Briefsafes |
| Pages you open | The site in question, and what a page shown in **View** loads from the web |
| A Briefsafe's first login | Podman downloads the container image if it is not there |

## What is kept on your computer

Your data folder, usually `~/.local/share/whaybench`, holds conversations' records, answers and maps, which files the
agents touched, the browser's profile with its sign-ins, and logs, which can name folders and conversations. Your files
stay where they are, and a Briefsafe keeps its data in its own folder. The full list is in [Settings and
data](reference/settings-and-data.md#find-your-data). Keep the folder and its copies to yourself.

Agents keep their own transcripts in their own folders, such as `~/.claude`.

To keep less, set **Conversation records kept (days)** or **(MB)** in **Settings → Preferences…**. Map nodes, the
**Answer** panel's history and saved maps are kept.

## How a Briefsafe is kept apart

The aim is that ideas, personal matters and secrets of a Briefsafe do not come out of it by the way.

| What | How |
|---|---|
| Its agents | Run in a rootless podman container with the Briefsafe folder. Programs, toolchains and the agents' plugins are there read only; the rest of your home folder, your other Briefsafes and your keyring are not |
| Its browser | A Firefox in the container. Its window comes out by a display of the Briefsafe's own, whose programs cannot type in other panels or pass for parts of Whaybench |
| Its conversations, map, memory and documents | Stay in the Briefsafe. Other conversations do not get them, and **View** does not read its pages out to them |
| What goes in | From an ordinary map, a branch you send with **Reflect in Briefsafe**. It waits in memory, where the system allows it, until the Briefsafe's tab takes it |
| On disk | Encrypted with gocryptfs while logged out, where the Briefsafe has a vault |
| Screenshots by Whaybench | Removed ten minutes after they were taken while a Briefsafe was open. One that cannot be removed is told on the status line and tried again, also after a restart |

| State | Records, map, documents | Your files in the folder |
|---|---|---|
| Logged out, with a vault | Encrypted | Plain files |
| Logged in | Readable by programs running as you | Plain files |
| Without a vault | Plain on disk; hidden in Whaybench while logged out | Plain files |

Its limits:

- The clipboard is shared with the window you are in, a Briefsafe's browser included, and through it with the desktop.
- The agents use their model and the network. Whaybench leaves the container's network to Podman.
- Use disk encryption for the files you work on. The Briefsafe's name, folder and whether it has a vault are readable too.
- Quitting Whaybench does not lock a Briefsafe. Log out, and check that it shows **locked**.
- Without podman or an image for your system, a Briefsafe's agents run as you, and the Briefsafe panel says so. A Briefsafe
  with a vault does not open there.

The guide is [Briefsafe](guide/briefsafe.md).

## Keys and sign-ins

| What | Where | If it is lost |
|---|---|---|
| A vault's key | Your keyring | Open the Briefsafe with its recovery key |
| Recovery key | Where you put it; shown once | With the key in the keyring too: the vault stays locked |
| Claude Code token for Briefsafes | Your keyring, one for all Briefsafes | Add it again with **Inner login → Claude** |
| Codex sign-in of a Briefsafe with a container | In the Briefsafe's own data | Sign in again with **Inner login → Codex** |

Anyone with a recovery key and a copy of the Briefsafe folder can read the vault. From a terminal, `whaybench token check`
says whether a Claude Code token is kept, and `whaybench token clear` removes it; tabs already running keep theirs until
they are closed. Revoke a token on claude.ai.

Ordinary Codex tabs share the sign-in of your own Codex.

## Add-ons

A bundled agent add-on runs without a question. For any other, the tab first shows the command, the settings files it
merges or writes and the instructions it gives the agent. Nothing of it is set up until you press <kbd>y</kbd>. You are
asked once for each add-on; one that changes afterwards is not asked about again.

A map style's instructions are shown once, before they first go to the agent. Codex asks you to trust
Whaybench's hooks itself, with `/hooks`.

## Releases

`install.sh`, `whaybench-x86_64-linux.tar.gz`, `setup-wsl.sh` and `WhaybenchSetup.exe` are signed with minisign. With
the file and its `.minisig` side by side:

```sh
minisign -Vm install.sh -P RWTwDOf9rBKzxEepAVlbLTan2g/RQFDuCZeqmU4Q+dNwf+wF+3a2Sfia
```

| Who checks | What |
|---|---|
| Built-in updater | The signatures of `install.sh` and the package, their version and the checksum, before an update is set aside |
| `install.sh` | The package's checksum always; its signature when `minisign` is installed |
| `curl … \| sh` | `install.sh` itself is not checked. [Check it first](install.md#check-a-release-signature) if you want that |
| Windows setup | `install.sh`, inside WSL, before it runs it |
