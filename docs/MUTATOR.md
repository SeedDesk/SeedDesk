# The Mutator

Press `Super+A` to open the Mutator. You describe what you wish SeedDesk
could do, an AI coding assistant (an **agent**) edits a private copy of
the code, and SeedDesk tests the result before offering it to you.

Your chats sit on the left. Right-click one for its **chat menu**.
Look above the conversation for **Changes**, **Settings** and the
button that lets you try the result.

## Before your first chat

On your first visit, choose **Set up a provider** (starting a chat before
connecting one takes you to the same place). Pick a provider you have an
account with, open a terminal (`Super+Q`), install its command-line
program (CLI) and sign in with the matching command.

- [Codex CLI](https://learn.chatgpt.com/docs/codex/cli) — `codex login` (uses a ChatGPT subscription with Codex access; API keys aren't accepted).
- [Claude Code](https://code.claude.com/docs/en/setup#install-claude-code) — `claude auth login`.
- [Antigravity CLI](https://antigravity.google/docs/getting-started/?tab=cli) for Google's Gemini models — `agy acp --login`.
- [Pi](https://pi.dev) — for your own model server, or any service you have an API key for; chats are sent there. Install version 1.1 or newer with `npm install -g @earendil-works/pi-coding-agent`, then list its address, key and models in `~/.pi/agent/models.json`.

Agents save their work under your [Git](../README.md#a-few-words-you-will-meet)
name and email address. If Git doesn't know them yet, the provider page
asks for both first: enter your name and the address you're happy for
others to see if you [share your work](#sharing-your-changes), then press
**Save**. That sets them for every Git project on your account, as these
lines in a terminal would:

```sh
git config --global user.name "Your Name"
git config --global user.email "you@example.com"
```

Back in the Mutator, press **Check and enable**. Once it passes, the
provider's models appear under **(+) New Chat**. To return here later,
right-click the Mutator's button on the desktop bar and choose **Settings**.

Before starting, remember that agents run as your user, can read other
chats and sent attachments, and [send context to their provider](../README.md#the-ai-part-honestly).

### How much could a chat cost?

A one-sentence request can send an agent reading dozens of files, so most
of what you pay for is code you never see. Codex and Claude chats display
cost estimates; check your provider's account page for actual billing, and
allow for [automatic repair chats](#automatic-repair-chats).

<details>
<summary>How a short request could add up to 60 cents</summary>

Providers bill in **tokens**, small chunks of text. Suppose an agent reads
100,000 new tokens and writes 10,000. Using SeedDesk's example rates for
Claude Opus 5.6 ($4 per million tokens read and $20 per million written),
that comes to 40 US cents to read and 20 to write. That's 60 cents
before any retries. Cached text costs less, faster modes can cost
more, and a subscription may cover the work.

</details>

## Your first change

It's the end of the day and you've just realised why it's been so quiet:
you left **Do Not Disturb** on after your morning meeting. You'd like a
reminder in a place you glance at fifty times a day.

![Sketch of the bar with Do Not Disturb on in both views. The preview adds a cat beside the clock and leaves the silenced bell in place.](images/sleeping-cat.svg)

*The bell is silenced in both views. On the right you have a second clue.*

[Check for KVM](INSTALLING.md#can-i-run-the-virtual-machine-tests)
before asking for the cat. It takes a virtual machine to test the bar.
If none of your test computers can run one, the change will get stuck
at the checks.

<details>
<summary>No KVM? Try an eight-minute pasta timer instead</summary>

Open **Stopwatch → Countdown**. Five minutes gives you a handful of
sticks. Ten gives you glue. Try the request below in place of the cat.

> Add an 8 min button next to 5 min and 10 min in Stopwatch's Countdown
> tab. Leave the other timers alone.

You can try that small edit without a virtual machine. For a first
experiment, you can stop at the preview. **Keeping** a change to SeedDesk
means [combining future updates with it](INSTALLING.md#keeping-it-up-to-date),
and that requires KVM on this computer.

</details>

Choose **(+) New Chat**. The model picker groups models into rows such as
**Flagship** (top models, best saved for hard bugs) and, when your enabled
provider offers them, **Budget**. Our screenshots use Claude's Opus 5.5,
though a **Budget** model is a good first choice here. Pick a model and
type your request in the box at the bottom.

> When Do Not Disturb is on, draw a small sleeping cat beside the clock
> on the bar. When I switch it off, the cat should disappear. Leave the
> clock and bell working as they do now.

### Sending your first message

Press `Enter` once to place your message in the conversation without
sending it yet. Read it back, add another thought if you like, then
**press `Enter` again with the input box empty** to start the chat. After
that, one `Enter` sends normally.

**Already see a drafted message when you open a chat?** SeedDesk writes
the opening for you in cases like crash investigations or updates. You've
joined at the read-it-back step — press `Enter` in the empty box when
you're ready to start.

### While the agent works

If the agent asks a question (say, whether the cat should appear on every
monitor), answer on the card above the input box. You can steer at any
time by typing another message — if it starts designing a litter of
animated kittens, tell it "One, please. Fast asleep."

The agent saves its work in a Git [**commit**](../README.md#a-few-words-you-will-meet), then SeedDesk runs the
**gate**, its [automated checks](TESTING.md). Small changes take minutes.
A first build or large edit can take hours. If a check fails, the agent
can try to fix it. If you want it to stop spending time or money on
the problem, press **Stop**. Closing the window leaves it working.

### Meet the cat

Open **Changes** above the conversation. A good first question is
"Why did drawing a cat change *that*?" Expect the file that
[draws the bar](DEVELOPING.md#find-one-thing-on-the-screen) and its
tests. For the timer, look for Stopwatch. If either change touches
[the installer](ARCHITECTURE.md#who-runs-as-what), ask why.

**Only try code you trust.** A preview runs as you, with access to your
files. Leaving the preview won't undo anything the code wrote.

Press **Try this version** above the conversation. If you see **Build
preview** there first, press it and wait for SeedDesk to prepare the
preview. Your windows stay open. The blue **Try this version** button
becomes a green **Approve & merge** button.

[![A Mutator chat with Approve & merge visible. The bell is silenced and the cat is asleep beside the clock.](images/mutator-approve.png)](images/mutator-approve.png)

*In this preview we've already switched on Do Not Disturb. Compare
[the same chat before trying it](images/mutator.png). The grey line
under the buttons identifies the chat's private copy and the version
it started from.*

Click the [bell](USING_SEEDDESK.md#notifications) and use the **Do Not
Disturb** switch in the panel. With it on, can you still read the time?
Turn it off in the same panel. Did the cat disappear?

**Cooking instead?** Close Stopwatch if it's open, launch it from **Menu**
and click **8 min** under **Countdown**. Check the time before you put
the spaghetti in.

### Keep it or leave it

- **Too big?** Press `Super+W` to leave the preview. Ask the agent
  to shrink the cat. The agent's work is still there.
- **Just right?** Press **Approve & merge** while the preview is
  running. Then [watch the change land](#how-a-change-becomes-permanent).
- **Had enough?** Leave the preview with `Super+W`, press **Stop** if the
  agent is working and leave the change unapproved with **Auto merge** off. You can
  [archive the chat](#making-room-for-another-chat) later. Stopping the
  agent doesn't withdraw an approval you've already given.

## Trying a change

The [bar can change live](ARCHITECTURE.md#from-a-change-to-your-screen).
A running app keeps the code it started with. That's why you need
to open a fresh Stopwatch to try a new timer.

You can ask a question about the result without starting the checks
over. If the agent edits the code again, the new version has to pass
before you can try it.

<details>
<summary>Don't see a working Try this version button?</summary>

Hover over a grey **Try this version**. If the preview is building
or checks are running, wait. If the hint offers a merge without a
preview, hold **Shift** to see **Merge untested** for the checked
version. If it tells you to restart SeedDesk first, save your work and
follow that instruction.

An edit to a guide usually shows **Merge documentation**. A change
to the [broker](ARCHITECTURE.md#the-big-idea) or installer can go
straight to **Merge untested**. The automated checks passed. You
haven't tried it live.

</details>

## How a change becomes permanent

In a preview, the cat lives only in one chat's private copy. Let's find
her a permanent home.

![Three stages from source to screen: 1 Install builds your desktop from your main copy; 2 Experiment lets a chat edit a private copy and show a temporary preview after checks pass; 3 Keep it approves the change, lands it in your main copy and publishes it to load with Super+W.](images/change.svg)

Open **Merge Manager** in the sidebar. It combines the changes you
approved and checks that they work together. That can take a while.
[Two good ideas can get in each other's way](TESTING.md#make-check-the-gate).

Read the [Merge Manager history](images/manager.png) from the bottom
up, following your chat's name. **Landed** means the change is saved in your
[main copy](INSTALLING.md#first-installation). You could close the
chat now and the cat would still be yours.

SeedDesk still has to turn that code into a desktop you can run.
Wait for **Published** and **Super+W activates it**. Press `Super+W`
to load it. Try the
bell again and switch **Do Not Disturb** back on. There's your cat.
For the pasta timer, reopen Stopwatch after the switch and look for
**8 min**.

If the Mutator offers **Restart SeedDesk** or **Build and restart** at
the top instead, save your work first. Both close open programs. The
second also builds the new version for you.

Changed your mind after landing? Ask a new chat to remove the cat while
keeping newer edits — there's no single undo button because later work may
build on it. If the desktop ever breaks,
[load an earlier build](INSTALLING.md#going-back-to-an-earlier-build) to
get back in without losing your code.

Your changes stay local by default. You can also
[send them to a Git server](#sharing-your-changes).

### Automatic repair chats

If two approved chats edited the same lines, Merge Manager hands the clash
back to the original chat as **Conflict** so the agent can reconcile them.
Once its checks pass and the agent has finished, the open Mutator hands the
result back to Merge Manager by itself. Merge Manager can still ask for your
approval again, for example when the fix adds administrator code. Review
**Changes** before giving it.

If merged edits fit cleanly yet a test fails on the combined code, leave
the Mutator open so it can start a **repair chat** automatically with the
failure log. Once the checks pass, a repair can land **without another
click from you**, even with Auto merge off. Sensitive repairs, such as changes to
administrator code, can still need a decision.

**Repairs spend from your accounts** and can switch models or
enabled providers on retries — even after starting on **Budget**. Disable
any provider under **Providers** in Mutator settings if you don't want
repairs using it, and set spending limits with the providers themselves.

## Safety and trust

While it works, an agent sits in a sandbox. The sandbox guards against
mistakes, not against an agent that means harm, and that holds from the
moment a chat starts, long before any change lands.

It keeps your personal files, such as `~/Documents` and `~/.ssh`,
normally out of the agent's sight, and stops a chat from changing your
main copy or another chat's work by accident. It doesn't stop the
agent, or anything the agent runs, from doing this:

- Reading other chats, the attachments you've sent and any
  [file or folder you share](#use-your-own-drawings). Share one with
  **Read & write** and the agent can change your originals before you
  ever see a preview, and leave things there that run as you when you
  later work in that folder, such as Git hooks or build scripts. Before
  a chat may change a place where your computer keeps settings or
  programs, the Mutator asks you first and says what could happen.
- Reading your sign-in with the AI provider and sending it over the
  internet. Whoever has it can use your provider account at your
  expense, including any connectors (such as mail or calendar) you
  added to that account on the provider's website, until you revoke it
  with the provider.
- Slipping code into a later build. To save time, chats share
  already-compiled pieces with each other and with SeedDesk itself. An
  agent can tamper with those pieces, and a later build that runs as
  you, outside any sandbox, may pick them up, even though that agent's
  changes never landed.
- Using your network like any program you run, including services on
  this computer and your home network.

Once a change lands, no sandbox is left at all: its code can run as
you straight away. You don't have to reload anything first. The automated checks, like the sandbox, catch mistakes, not an
agent that means harm.

That's why **Auto merge** in the chat menu deserves a moment's thought.
It lets the agent send its tested changes to Merge Manager without
asking you. Turn it on only for an agent you'd trust with your account.
Changes to [administrator code](ARCHITECTURE.md#who-runs-as-what) still
wait for your press while **Never merge code that runs as root
automatically** stays on under **General** in Mutator settings.

## Questions and cards

"Should the cat appear on both screens?" is an ordinary question.
"May I read your crash report?" asks to share data that can hold private
details. Read the card before answering. To share raw logs or grant a
virtual machine, the button needs a real press: yours, or that of an agent
you let control the Mutator window through
[Take Over](#letting-an-agent-see-and-touch). Typing "yes" won't do it.

---

**Got your cat or your timer? You're done.** What follows is for another
evening, when you have a second idea.

## Chats and models

"An owl," says your night-shift friend. "I'd have picked an owl."

Keep the cat chat. Start a new one for the owl. Now you can try a dozen
pairs of enormous eyes without losing the cat. To show the agent which
part of a SeedDesk app you mean, press **Point at...** and click it.

Want another opinion on the same drawing? Wait for the agent to finish,
right-click the chat in the sidebar and choose **Switch to mixed chat**.
Type "Can you still tell it's an owl at this size?" and click another
model above the input box. It gets the conversation so far. You choose
who answers each time.

## Your copy and the agents' copies

Each chat that edits code gets a **worktree** — a private folder on its
own Git branch — so you can preview one chat while another is still
working. Say a second chat moves the clock while the first is drawing
the cat. Once the clock move lands in your main copy, which the Mutator
calls *canonical*, choose **Merge canonical in** from the cat chat's menu.
If the agent is still working, the merge waits until it stops. Your next
request in the cat chat then starts from the new clock position.

## Bigger jobs

Why pick one animal? Ask for a little chooser with room for both.
Open **Settings** above the conversation to give this chat what it needs.

### Use your own drawings

In **Files and folders**, share the folder with your sketches. Leave it
on **Read only** to protect the originals. The provider can still receive
the contents. A folder you add to **Read-only directories** in the
Mutator's **General** settings is available to every chat.

### Get a second pair of eyes

Turn on **Coordinator** and pick the models it can use. Ask one agent
to build the chooser and another to check it on a narrow bar. The
coordinator can start those extra conversations, called **child chats**,
on your accounts and bring their work back here. It can share your
sketches with them, with at most the access you gave it.

### Let the work continue

"Keep making the chooser faster" has no finish line. Turn on **Keep
Going** and write down that goal. Each time the agent stops on its own,
SeedDesk reminds it of the goal, so it carries on. **It can keep
spending money while you are away.** Switching Keep Going off ends the
reminders. Press **Stop** as well to end the work already under way. If
the agent gets stuck, it can switch Keep Going off itself and tell you why.

Along the way the agent hands versions that have passed the checks to
Merge Manager. With [Auto merge](#safety-and-trust) on, they're approved
without asking you. With it off, the agent keeps working while the
newest version waits for your approval, replacing any older one. Press
**Merge submitted work** to approve it.

## Letting an agent see and touch

Your owl covers the clock on a laptop. Can the agent reproduce that?
**Grant VM** gives it a disposable virtual machine running SeedDesk.
It can click around and take screenshots there. Once the machine is
running, **Watch VM** lets you watch live. **Take VM away** ends the
agent's access and shuts the machine down.

To show a problem inside a real app, choose **Take Over...**, pick
the window and press **Allow control**. Other windows can inherit
that access when SeedDesk verifies they opened from the shared one,
including the app's own dialogs. A coloured pointer shows where
the agent is working. **Allow control** is your whole decision: the agent
may then do everything you could do in those windows, and SeedDesk asks
you nothing more. The lock screen, the administrator prompt and SeedDesk's
permission questions stay yours.

When you use the window yourself, the agent's input and screenshots
pause. It can still use functions the app provides, like reading a
timer. Choose **Resume** to hand back control or **Stop control** to
end access. **Sharing the Mutator window itself lets the agent make every
press SeedDesk otherwise keeps for you there, cards and merges included**
([details](agents/reference/WINDOW_CONTROL.md)).

## Making room for another chat

A yellow `!` on **(+) New Chat** means SeedDesk expects less than
200 GiB to remain after allowing for active chats. Red means less
than 100 GiB. You can still start a chat. **Worktree storage** in
[Mutator settings](#before-your-first-chat) lets you add another disk.

Use **×** to archive a finished chat. The conversation and committed
work stay available in **Archive**. If SeedDesk warns about changes
the agent hasn't committed yet, press **Keep it**: archiving would remove them. Ask the agent to commit
them, or choose **Keep worktree on Archive** in the chat menu first.
Archiving alone doesn't stop an agent, so press **Stop** first if it's
still working.

The **Backup** tab in Mutator settings can export conversations,
attachments, activity, check logs and Merge Manager decisions. The zip
also contains text you've typed but not sent yet, so keep it private. The zip doesn't back up your
[main copy](INSTALLING.md#first-installation) or your own
[asset repositories](APPS.md#asset-repositories). Back those up separately.

## Sharing your changes

Want the owl on your second computer too? First give Git a destination
of your own, such as a copy of SeedDesk under your GitHub account. The
destination Git calls `origin` is usually the official project, and
SeedDesk never pushes there. The last paragraph of
[From the Mutator to a pull request](../CONTRIBUTING.md#from-the-mutator-to-a-pull-request)
shows how to change it.

**Push landed work to origin** in the Mutator's **General** settings
applies to SeedDesk and **all** your [development repositories](APPS.md#asset-repositories).
If you've set your own SeedDesk destination, turning this on can send
the whole current branch there immediately, including your manual
commits. For a development repository, turn it on **before** the app lands.
Otherwise the upload may wait for your next change there.

## Maintainer Mode

Turn on **Maintainer Mode** under **General** in Mutator settings only if
you help maintain SeedDesk itself. It adds tools for reviewing pull
requests and [tracking down unreliable tests](TESTING.md#flaky-tests)
and enables [extra update checks](FILES_AND_DEVICES.md#while-the-desktop-is-running).

---

**Optional reading** · [How SeedDesk is built](ARCHITECTURE.md)
