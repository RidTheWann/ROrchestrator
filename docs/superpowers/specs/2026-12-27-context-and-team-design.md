# More room in a chat, and a team that works together

Approved in the conversation of 2026-12-27.

## Why

Big jobs should come to an end without getting stuck or forgetting half of it. The user added: a session keeps
too little context; find the safe spot.

What was wrong:

- Agent Chat took every combo for a model with 128k tokens.
- It made room at 75% of the window, by a guess of 3.6 bytes for a token. The guess can be wrong by a third in both
  directions, so 75% was not safe either.
- To make room it threw away all results of tools but the last eight, and a summary kept nothing but the last request.
- When a provider refused a conversation as too long, the turn ended.
- The orchestrator split a request once, before the first answer. From the first tool on, the lead was alone. It knew
  only the names of the others, they could read nothing, and nobody saw that they worked.

## Goals

1. **Context**: use as much of the window as is safe, throw away as little as possible, and show what fills it.
2. **Team**: in Agent Chat the lead can hand out parts at any step, sees what each member is good at, lets parts build on
   each other, and sends a part back once. The user sees who does what.
3. Other apps profit too: a conversation that does not fit one member of a combo goes to a larger one, and the plan of the
   orchestrator knows the members and may have an order.

Not goals: memory from chat to chat; members of the team that change files or run commands; trimming what other apps send.

Failure would be: secrets reach a member of the team, a combo that worked stops working, or simple questions get slow.

## The safe spot

| What | Value | Why |
|---|---|---|
| What the model takes in | its window. For GPT-5 and later outside of Codex the window less the longest answer | OpenAI takes 272k of 400k; the Codex entries are such limits already. Claude takes input up to the window. |
| Kept free | 10% of that, or the longest answer up to 16k tokens, if that is more, but at most a quarter | Codex makes room at 90% too. A step of the agent is rarely longer than 16k. |
| Size of the conversation | as the model counted it for the last request, plus what came since | A guess is only needed for the first request (3.3 bytes a token). |
| After making room | 60% | So that it happens rarely: each time costs the cache of the provider. |

200k: 150k before by a guess, now 180k measured. 1M: 750k, now 900k. A combo of 1M models: 96k, now 900k.

If a provider still refuses, the chat makes room by itself, goes on, and remembers the smaller limit of that model until the
program ends.

Room is made in this order: results of tools, the oldest first and only as many as needed; then a summary, which keeps the
last request and the latest steps word for word (up to a quarter of the room, at most 100k tokens). `/compact` keeps only the
summary, as before: whoever asks for it wants room.

For a combo the window is that of its largest member, because a conversation that is too long for the others goes there. If
that one is not available, the refusal of the next one makes room as described above.

## Approaches for the team

1. **The lead has a tool, `delegate`** (chosen). It can use it at any step, look at the results and ask again. Order and
   repair come from the loop that exists already.
2. **The plan of the gateway gets tools and events.** One path for all apps, but it stays before the first answer, and the gateway
   would have to know folders and permissions.
3. **Members as chats of their own.** They could change files, but two agents in one folder destroy each other's work.

## How the team works

- `delegate({tasks: [{worker, title, task, after}]})`: up to 8 parts at a time, 24 for each message of the user. `after` names
  earlier parts whose results a part needs. Parts without it run at the same time.
- The lead sees each member with its window, what it can read, and its places in the published benchmarks.
- A member gets the request, its part, and the rules of the project; not the conversation. It has `read_file`, `find_files` and
  `search`, and nothing else. A file that needs a yes, such as `.env`, is refused, also in Ultra access: the user agreed to
  the provider of the lead, not to all of them.
- If a member fails, the next one takes its part. If all fail, the lead does it.
- Requests of members go through the combo, so keys that may only use the combo keep working.
- The card shows each part: who, what it is doing, how long, done or failed, and its report.
- The setting is the strategy of the combo, as before. Every other model and combo works as it did.

Other apps cannot give a member files. There the gateway keeps planning before the answer, now with what each member is good
at, with `after`, and with longer results. No repair round there: nothing could be shown while it runs.

## What the user sees of the context

The percentage in the header opens a dialog: instructions, rules of the project, tools, conversation and results of tools with
their tokens; the window; where room is made; which model answered; and **Summarize**.
