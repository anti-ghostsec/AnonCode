# Reviewer loop

A per-chat reviewer for the agent. Arm it with what the reviewer should check; after every turn
the reviewer reads that turn's work and replies in the chat with the next step, or says the loop
is done or blocked.

Everything the loop tells the agent is an ordinary message in the chat, readable exactly as the
model received it. Nothing is added to the model's context out of sight.

The reviewer runs in its own short-lived child chat, so it never sees old turns and reports its
own cost. It can use a different model.

## Commands

```
/loop <review instructions>       arm a loop for the current chat
/loop <mission> :: <review>       arm with an explicit mission
/loop start <review>              arm even when the text begins with a control word
/loop review <instructions>       change the reviewer's instructions
/loop task <mission>              change the mission (task default clears it)
/loop model <provider/model>      use another model for the reviewer
/loop model default               use the agent's model for the reviewer
/loop cost <usd|default>          combined chat + reviewer cost limit
/loop for <time> <review>         arm for a limited time (30m, 2h, 1h30m, 5 hours)
/loop time <time|default>         change the time limit
/loop note <text>                 queue a note while it runs
/loop                             show status
/loop pause | resume | clear
```

In the AnonCode window the same controls are behind the **Loop…** button.

## Goals, verification and the strategist

- When the loop is armed, the mission is split into a few goals, each with how it will be
  checked. The kickoff and every round's message list them, marked open or met.
- "Done" needs quoted tool output for every goal and no remaining work; otherwise the loop
  goes on with what is missing. Then a verifier, in its own chat with no file-editing tools,
  runs the checks itself. Only when it confirms does the loop finish.
- Every 5 rounds, and whenever a round stalls, a strategist looks over the whole task record
  and suggests what to try. Its hints go into the next round's message; the agent acts on each
  or says why not. Three passes in a row with nothing new to try pause the loop; two passes in
  a row where the only work left needs you pause it and put the question in the chat.
- At 90% of the round, time or cost limit the agent is told once to save its results and
  summarize instead of starting something new.
- A turn that ends after thinking, with no reply and no tool call, is sent back (twice at
  most) before the reviewer judges it.

## What the reviewer is given

1. Its instructions.
2. The mission: the one given to `/loop`, or else your latest message when the loop was armed,
   together with any you sent just before it with no reply in between. Older, already answered
   requests are not part of it.
3. The agent's last message of the turn.
4. That turn's tool calls and their output.
5. New messages from you in that turn.
6. The goals, and its own last two verdicts (older ones are left out on purpose).
7. The task record from the harness plugin: what tool results say happened.

## Limits

- 50 rounds at most; three rounds without progress pause the loop. A round without progress is
  one with the same reason as before, no tool calls, or the same instruction as before with no
  new result in the task record.
- Optional cost and time limits pause it too: `/loop for 2h <rules>` arms it for two hours, and
  `/loop time 1h30m` changes the limit of a running loop, counted from now. Times are written
  like 30m, 2h, 1h30m, 5 hours or 1 day; a bare number is minutes. When the time is up the
  loop stops the agent and says so in the chat. Resume starts a fresh time budget, keeps the
  round count, goals and the reviewer's memory, and names the last tool call if it may not have
  finished. A loop paused at its round limit gets 50 more rounds.
- A restart, an interruption, a failed turn or an unreadable reviewer reply pauses it.
