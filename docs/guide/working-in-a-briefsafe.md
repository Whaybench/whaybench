# Working in a Briefsafe

Use a Briefsafe when work spans several conversations and you want one place for decisions, open work and documents. A
Briefsafe keeps its own map and change history. It has a folder of its own, kept apart and, where possible, encrypted:
see [Briefsafe](briefsafe.md).

## Create a Briefsafe

Choose **Panels → Briefsafe** and click **New Briefsafe**. Enter a **Briefsafe name**, choose a **Briefsafe map**, then
click **Create** or press <kbd>Enter</kbd> in the name field.

| Starting map | What you get |
| --- | --- |
| **Empty map** | A Briefsafe you can fill in as you work |
| A saved map | A copy of the saved map as the first area in **Ideas** |
| Another conversation | Its whole map as the first area in **Ideas** |

The picker shows up to 15 saved maps and lists other conversations outside Briefsafe that have a map. To use the map of
an ordinary conversation you have selected, choose **Conversation map → Save map** first. If creation fails, read the
reason in the status line.

Whaybench makes the Briefsafe folder under `~/work` when available, or in your home folder. To start with files from an
existing folder, run this from a terminal outside Briefsafe:

```sh
whaybench-briefsafe new redesign "Redesign" --folder "$HOME/work/redesign" --from "$HOME/old-site"
```

Replace the example paths with your own. Whaybench copies the source into a new folder and starts fresh records there; a
`.whaybench` folder in the source is not taken over. The destination must be outside the source. An existing destination
or an unreadable source stops creation.

## Open a Briefsafe and start a conversation

Select the Briefsafe in the panel's dropdown. A new Briefsafe starts **locked**. Click **Log in** to see its
tabs. See [Briefsafe](briefsafe.md) for encryption and containers.

| Tab | What you can do |
| --- | --- |
| **Sessions** | Start or reopen a Briefsafe conversation |
| **Ideas** | Read the Briefsafe map. Its top-level entries are areas, with their items below. Use **Open items** to find work still open |
| A document's name | Read that document and ask for changes |
| **Recent changes** | See changes to the map and documents |

In **Sessions**, click an agent's name above the list to start a conversation. Click an existing conversation to open
it. To sign in to Claude Code for Briefsafe, click **Claude** beside **Inner login**. **Log out** asks for confirmation
when any of the Briefsafe's conversation tabs are open. If you confirm, those tabs close.

## Reflect a map branch

Right-click a node in the [conversation map](conversation-map.md) or an opened map. Choose **Reflect in Briefsafe**
and select an existing Briefsafe. The request includes the branch and context from the nodes above it. It asks the
agent to compare the branch with **Ideas** and add only new information.

For a Briefsafe, log in and keep a running conversation open in a tab. It goes to the conversation the branch
came from if that is in the Briefsafe, else to the Briefsafe's most recently active one. If Whaybench reports that no
conversation is running or no tab is open, open that one and send the branch again. A map from a Briefsafe can
reflect only into that Briefsafe.

A sent message means the request is queued. Check **Ideas** after the agent replies. When an item has a source link,
click it to open the map at that node. If the source map is missing, Whaybench reports that it cannot open it.

## Check the work queue

The work queue is the list of branches you sent to a Briefsafe and how far the agent is with them.

Each reflection request creates a work item. To see its state, ask your agent to run the command below. Use a
conversation in the Briefsafe, and replace `ID` with the Briefsafe ID.

```sh
whaybench-briefsafe queue ID
```

| State | Meaning |
| --- | --- |
| `waiting` | The agent has yet to claim the request |
| `taken` | A conversation has claimed the request |
| `done` | The agent has marked the request finished |

Another conversation can claim the same item after 30 minutes. Sending the branch again creates a new item.
Document change and restore requests go to the selected conversation instead, and go in when its turn ends.

## Add a document from a template

Log in to the Briefsafe, click **+ Document** and choose a template such as **WBS** or **Change proposal**. Whaybench
opens a copy in its own tab. Choose the same template again to make a numbered copy. The list shows the templates the
Briefsafe copied when it was made; templates installed later do not appear in it.

To install your own template, put a Markdown file in a folder under `addons/briefsafe-docs` in your Whaybench data folder.
The filename supplies the label in English. See the [template guide](../../addons/briefsafe-docs/README.md). If the folder
has only a supported office document or spreadsheet, Whaybench uses LibreOffice to make a Markdown copy while the
Briefsafe panel is open. If conversion fails, fix the reported cause and remove the `.error.txt` file beside the original
to retry.

## Ask for a document change

Select a running conversation of the same Briefsafe with an open tab. Open the document
tab and use **Contents** to find the section you want.

Click **[Request change]** by a heading below the title, or **[Request change to this document]** at the top. Enter
**Request details** and click **Send**. If Whaybench reports **Request not sent · No conversation tab open**, open
the conversation and send the request again.

## Review or restore a change

Open **Recent changes**. It starts at **7 days** and shows the newest changes first. Choose **Today** for the last 24
hours, **30 days** for a longer view, or **All** for the history still available, up to 500 records. Click a section's
name to open the document there.

Where it appears, click **[Details]** to compare a map item or document section before and after the change. **[Restore
section]** and **[Restore item]** send a request to the selected conversation right away. Use **[Request rework from the
earlier version]** to tell the agent what to change from that version.

History keeps copies for up to 30 days and records for up to 365 days. The 50 MiB limit per Briefsafe can shorten both.
You may see a record after its copy is gone.

## Archive a finished document

Ask your agent to archive the document. Its tab goes away, and you can still read the document and its history.
Choose **+ Document → Archived documents** and select its name to read it while it is archived.
