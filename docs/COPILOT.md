# Meeting Copilot

The meeting copilot is a live assistant for calls on Windows. It listens to
both sides of a conversation, answers questions as they are asked, searches the
web when facts matter, and stays invisible to screen sharing.

## Start a session

- **In a call, press your dictation shortcut** (default <kbd>Ctrl</kbd> +
  <kbd>Space</kbd>). When AgentDictate detects a meeting, the shortcut opens the
  copilot instead of dictating. Once the copilot is running, the shortcut
  dictates as usual, so you can still dictate into the meeting chat.
- **From the tray**, choose **Meeting Copilot**.
- **From a terminal**, run `agentdictate copilot`.
- **By itself**, when **Opens** is set to **By itself when a call starts**.
  The copilot then opens as a call begins. If you end it during that call, it
  stays closed for the rest of the call; the dictation shortcut still reopens
  it.

A meeting is detected when a call app or browser (Zoom, Teams, Meet, Webex,
Slack, Discord, and others) is using the microphone, or when a meeting window
is open. **Opens** in Settings, under Meeting Copilot, chooses between **With
my dictation shortcut in calls** (the default), **By itself when a call
starts**, and **Only from the tray**, where the shortcut always dictates.

## Settings

The copilot's settings are in the AgentDictate window's **Settings**, under
**Meeting Copilot**. Seven are shown: **When to answer**, the **Answer
engine** with the key it needs (the OpenAI key is always offered, since it
also transcribes), **Meeting type**, **Opens**, **Save meeting notes**, **Your
name**, and **About you**. Everything else waits behind **Advanced**, which
starts closed, in four parts:

- **Answers:** Hints on the bar, Instant answers, Search the web, the full and
  instant answer models, Thinking time, the rewrite engine, and Custom
  instructions.
- **Audio and language:** Spoken language, Translate what they say, and
  **Don't transcribe my side**, which stops transcribing your microphone. The
  other side is always heard.
- **Privacy and screen:** Hide from screen sharing, Use my screen, Live
  insights, and Remember past meetings.
- **Connections:** the AssemblyAI key, the calendar feed, the webhook, Company
  knowledge, and, when that is Leadlord, its setup.

**Ask your documents** comes last under Advanced. During a call, the sliders
button at the top of the panel opens a short sheet with **When to write a line
to say**, **Goal for this meeting**, **Meeting type**, **Spoken language**,
**Open knowledge folder**, and **More settings**, which opens the AgentDictate
window's Settings.

The copilot appears as a small bar at the top center of the primary monitor.
At rest it spells nothing out. From the left it is:

- **The orb.** Click it for a line to say, the same as <kbd>Ctrl</kbd> +
  <kbd>Enter</kbd>.
- **The status.** The meter shows audio from both sides and the timer shows
  the session length. It is also where you hold the bar to drag it: a click
  there never stops the listening. If listening is paused or the audio fails,
  the status becomes the button that starts it again.
- **The chevron.** Opens and closes the panel: answers, the transcript,
  the question box, pausing, and settings.
- **Hide**, and **End**, which asks for a second click.

Put the mouse on any of them and its name and shortcut show in a small label
under the bar. The bar stays where you drag it, in this meeting and the next,
and the panel moves up if it would open past the bottom of the screen. Clicks
beside the bar and panel reach the window underneath. The copilot starts
listening immediately.

While a session is listening, its own icon sits in the notification area, even
when the window is hidden: click it to show or hide the copilot, or right-click
it to end the session. A session also ends on its own, with its wrap-up and
notes, a minute after the meeting it detected is over and the line goes quiet,
or after 15 minutes in which no one speaks.

## Prepare for a meeting

On the **Meetings** page of the AgentDictate window, choose **Prepare for a
meeting** and paste whatever you have: your questions, notes, or a brief
someone wrote for you, with who the meeting is with and what you need to
decide. Choose **Prepare**. Your instant model turns it into a list of
questions, the facts each one needs before its answer is clear, and the
meeting type. Check the list, and **Edit** the text if something is off.

Then start the copilot in the meeting as usual:

- **It tracks every question.** The bar shows how many are answered, such as
  **2/6**; click it for the list. A question is **answered** only once they
  gave something specific for each fact it needs. A vague reply ("it depends",
  "very affordable") leaves it **still unclear**, with what is missing. They
  can answer a question you have not asked yet, or several at once.
- **It prompts you at a pause.** When both sides are quiet, the bar shows the
  line to say next: **Follow up** presses on the gap in what they just said,
  and **Ask** raises the question that fits the conversation best, not simply
  the next number. It stays quiet while they explain, when they are waiting
  for your reply, and when you have just asked something. When they are
  wrapping up, it gives the open question that matters most. Prompts come even
  when answers are set to **When I ask**, and at most every 20 seconds.
- **You stay in charge.** Click a question in the panel to put it on the bar
  now, or its circle to tick it yourself. While the panel is open, suggestions
  appear there under **Ask next** instead of on the bar. Ending the meeting
  says how many questions are still open.
- **The line to say knows the plan.** Its lines, and the answers to what you type,
  draw on your questions and what has been learned so far.
- **The notes answer them.** The wrap-up lists each question with its answer
  or what is still unclear, then **Where this leaves you** for the decision
  you described. The follow-up email asks for what is missing.

The plan is for one meeting. If the conversation turns out to be a different
one, the copilot leaves the plan alone and keeps it for later. Its meeting type
replaces your saved one for that meeting only. The plan is kept, with what was
learned, until you replace or **Clear** it; a later meeting does not use it
again unless you **Edit** and **Prepare** it anew. It is stored in
`%LOCALAPPDATA%\AgentDictate\meeting-plan.json`.

`agentdictate copilot --plan prep.txt [call.txt] [--engine=claude:sonnet]`
shows what would be prepared from a text file and, given a script of `Me:` and
`Them:` lines, what would be tracked and prompted after each.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| <kbd>Ctrl</kbd> + <kbd>Enter</kbd> | **Line to say**: what should I say right now, using the conversation and your screen. Press it again for everything behind the line |
| <kbd>Ctrl</kbd> + <kbd>\\</kbd> | Show or hide the copilot |
| <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Enter</kbd> | Type a question |
| <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Backspace</kbd> | **Catch me up**: what the last two minutes covered and what is waiting on you |
| <kbd>Esc</kbd> | Stop typing and return focus to your meeting |

These shortcuts exist only while the copilot runs. If another app already owns
one, the copilot uses <kbd>Alt</kbd> as an extra modifier and shows the actual
keys on its buttons. <kbd>\\</kbd> means the key that types a backslash in your
current keyboard layout: on Canadian French, show or hide is <kbd>Ctrl</kbd> +
<kbd>Shift</kbd> + the key left of <kbd>1</kbd>. Switching layouts moves the
shortcut with it. While the copilot runs, <kbd>Ctrl</kbd> + <kbd>Enter</kbd>
does not reach other apps, including chat apps that use it to send.

## What you see

- **Hints, on the bar.** Without a keypress, the bar shows one short line when
  a glance would help, and nothing when it would not: what a term the other
  side just used means in this conversation (**SLA**, **SOC 2 Type II**), a
  fact from your documents that answers what they just asked, or the point to
  make when they ask you something or push back. The instant model decides
  this in context from your profile, your knowledge, and what you have said
  yourself; there is no list of terms, and most lines get no hint.
  - A hint is a note to yourself, never a sentence to read out.
  - A fact or a point is shown only when it rests on your own documents,
    your profile, or what was said in the call. What the model would say from
    general knowledge is left out, so every word on the bar is one you can
    stand behind. What a term means is the one thing general knowledge is
    used for.
  - A point is for when you have not started answering. One that arrives
    while you are already speaking is not shown.
  - Each hint leaves after about nine seconds, or with **✕**. Nothing is
    shown twice in a meeting, in the same words or in others, and a new hint
    waits eight seconds after the last.
  - Press <kbd>Ctrl</kbd> + <kbd>Enter</kbd> on a fact or a point for the
    full line to say, which makes that point and is already drafted.
  - Hints never cover a line you are saying or a panel you are reading, and
    an alert keeps the bar until it has had its time.
  - A hint leaves by itself after about nine seconds; the line along its
    lower edge shows how long it has. It stays while the mouse is on it.
  - A hint that names a fact says where it is from, in words: **From your
    docs**. **Say it** on the hint is the line-to-say shortcut.
  - One you missed is still in the panel, under **Hints so far**.
  - Every hint shown is saved with the notes, under the copilot's answers,
    so you can check afterwards what the bar told you.
  - They need the **Claude API** or **OpenAI API** engine. **Hints on the
    bar**, under Advanced, Answers, turns them off.

  `agentdictate copilot --hints <meeting.md | call.txt>` replays a saved
  meeting's notes, or a script of `Me:` and `Them:` lines, through the live
  instant model and prints each hint under the line that raised it, with how
  long the model took. `--limit=<n>` stops after that many lines,
  `--model=<id>` tries another model, and `--no-brain` leaves the brain
  unread. It is the way to see what the bar would have shown before trusting
  it in a call, and it costs a model request per line.
- **The panel opens when you ask for it.** The chevron, the settings button,
  a typed question, a quick action, **Catch me up**, and a second
  <kbd>Ctrl</kbd> + <kbd>Enter</kbd> open it. Nothing the copilot notices
  opens it by itself, with one exception: when your side is not transcribed,
  a line to say opens in the panel because the bar cannot follow your voice.
- **The line to say, on the bar.** An answer you are meant to say does not open
  the panel. The bar widens to show the phrase to say now and, under it, the
  next one. Words fade as you say them and the next phrase moves up, whether
  you read the line or put it your own way; when you say something else, it
  waits. It moves with your voice as your microphone hears it, and the
  transcript, which arrives a moment later, corrects it. The bar goes back to
  its usual size when you finish, when the conversation moves on, or after 30
  seconds in which you say none of it. **✕** puts the line away sooner. If
  research then finds the line was wrong, it comes back marked **Corrected**.
- **Everything behind it.** <kbd>Ctrl</kbd> + <kbd>Enter</kbd> again, or the
  arrow on the bar, opens the panel with the researched answer, sources, and
  rewrites. If they have said more since, the shortcut asks for a new line
  instead. The panel otherwise opens only for what you ask to read, such as a
  recap or a typed question, and for every answer when your side is not
  transcribed. When no quick draft was written, the line on the bar is the
  answer's opening paragraph. An automatic answer joins the panel when it is
  already open.
- **Instant and researched answers.** Every answer streams in two lanes. A fast
  model drafts a line you can say in about a second. Meanwhile the main model
  researches, using web search when needed, and streams a verified answer with
  sources underneath. The instant draft never states specific prices, versions,
  dates, or news it cannot verify.
- **Rewrites.** Under the line to say, **Shorter**, **More casual**, **More
  specific**, and **Another way** rewrite it in about a second with the
  quickest model, or with Claude Sonnet through the `claude` CLI and your Claude
  subscription when **Rewrites** is set to **Claude Sonnet**; if Claude is
  unavailable, such as when the CLI is signed out, the quickest model rewrites
  instead. More specific draws on your documents and on what research
  added to the answer, never on invented figures. **‹ ›** switches between
  versions; copying and the meeting notes use the one you settle on.
- **Automatic answers.** When the other side asks you something and pauses
  for your reply, an answer appears without a keypress. The fast model judges
  each thing they say in context, so requests without a question mark ("walk
  me through your pricing") and objections count, while rhetorical questions,
  questions they answer themselves, remarks to someone else, and advice do
  not. A question is drafted the moment it is transcribed, while it is being
  judged, and shown only once confirmed; a rejected draft is discarded unseen,
  so checking adds almost no delay.
- **When to write a line to say.** The first choice in the copilot's
  settings, both in the AgentDictate window's Settings under Meeting Copilot
  and at the top of the in-call settings sheet. **Automatically** answers as
  described above. **When I ask** writes a line only when you press
  <kbd>Ctrl</kbd> + <kbd>Enter</kbd> or click the orb; it is the fastest way
  to one, because nothing waits for the other side to stop talking. Hints,
  the transcript, insights, and notes work the same in both.
- **Live insights.** In the panel: the current topic, a short summary, and any
  unanswered question directed at you as a card you can click to answer. Insights also tell a conversation you take part in from a
  presentation or a video or podcast you are watching; in the latter two,
  automatic answers pause and the panel says so, while insights and notes
  continue.
- **Typed questions.** What you type in the panel is answered for you to
  read: the answer in a sentence or two, then a few bullets if they add
  something. It is never written as a line to say and never ends with a
  question for the other side, and your written answers are not used for it.
- **Quick actions.** Catch me up, Recap, Fact-check, Follow-ups, and My
  screen, in one row above the ask box. Each is answered to be read. The line
  to say is asked for on the bar.
- **Transcript.** Everything said, labeled **You** (your microphone) and
  **Them** (system audio). When more than one person speaks on the other side,
  the copilot tells their voices apart and labels them **Them A**, **Them B**,
  and so on, in the transcript, the notes, and what answers see. Voices are
  matched by timbre and pitch, on this PC; people who talk over each other or
  trade lines without a pause share one label.
- **Names.** Labels become people's names as soon as they are clear: someone
  introduces themselves ("Hi, I'm Sam"), answers after being addressed by
  name, or is highlighted as speaking in the meeting app's window (Teams, Zoom,
  Meet, and others) while their voice is heard. A name from the window needs
  two sightings, or one when the call shows a single other person. Names
  appear in the transcript, answers, notes, and the follow-up email. Click a
  name or **Them B** in the transcript, or a chip in its **People** row, to
  type a name or pick one shown on screen; your names always win, and
  **Forget** clears one.
- **Where a line comes from.** Under the line to say, a small mark reads
  **From your docs** when its facts come from your documents, profile, or the
  conversation, and **General knowledge** when they do not.
- **Several answers at once.** In the panel, a new answer no longer stops the one being
  written: the earlier one keeps streaming just below it, so the first half of
  a two-part question is not lost.
- **Goal.** Each meeting type has a short list of what a call should cover (a
  sales call: their problem, budget, decision maker, timeline, next step).
  Type a **Goal for this meeting** in the in-call settings sheet, such as "get
  a second meeting, ask about budget", and each part joins it. The list is
  not shown: lines to say steer toward what has not been covered yet. The
  goal is cleared when the meeting ends.
- **Commitments.** When you commit to something ("I'll send that Friday"), it
  is saved with the notes and goes with the meeting to Leadlord HQ or your
  webhook, where it is followed up. The copilot keeps no task list of its
  own.
- **Alerts.** One line on the bar, once any line you are saying is done.
  While you are only listening, the copilot alerts you when someone says your
  name; <kbd>Ctrl</kbd> + <kbd>Enter</kbd> asks what to say. Set **Your name**
  in settings; it defaults to your Windows account name. It also flags a
  figure you state that your own documents contradict. A panel you already
  have open shows the alert in full, with what was said in the 30 seconds
  before.
- **Notes.** Type `note: they renew in March` in the ask box to keep
  something. Notes appear in the transcript and are worked into the summary.
- **Before you start.** Once the copilot knows who is on the call, from a
  name in the conversation or your calendar, it shows the last meeting with
  them and what you still owe them.
- **Calendar.** Paste a private `.ics` address into **Calendar feed**, under
  Advanced, Connections (Outlook:
  Settings, Calendar, Shared calendars, Publish a calendar). The meeting under
  way then names the notes and offers its guests as names for the voices.
- **Translation.** Choose a language under **Translate what they say**, in
  Advanced, Audio and language.
  Lines in another language get a translation under them in the transcript,
  and the line to say comes with its meaning. **Spoken language** fixes the
  language transcription expects; it applies from the next meeting.
- **When the meeting ends.** The copilot writes notes with a summary, key
  points, decisions, action items, open questions, a section for the meeting
  type, and, when you took part in a conversation, a ready-to-send follow-up
  email with its subject line. When you end it, the bar says **Saving your
  meeting…** for the few seconds the last words take to be transcribed. Then
  the AgentDictate window opens on that meeting's page with its transcript,
  and the bar leaves. The summary and the email take up to a minute more and
  appear on that page by themselves; until they do, the page says they are
  being written. **Send to Leadlord** stands under the title once they are in,
  the email has **Copy** and **Open in mail app** on it, and **Copy notes**,
  **Open file**, and **Delete** are in the corner.
- **Wrap-up.** Where the AgentDictate window cannot be opened, a small **Notes
  ready** bar appears instead, with **Wrap-up** and **Draft email**; it leaves
  by itself. The wrap-up shows the notes with **Draft email**, which opens the email as a
  draft in your mail app (Outlook, when it handles email links) and never sends
  it, **Copy email**, **Open notes**, and the full transcript one tab away. An
  email too long for a mail link opens with its subject, and its text waits on
  the clipboard to paste in; press **Done** when you are finished. Notes, with the
  copilot's answers and the transcript, are saved in
  `%LOCALAPPDATA%\AgentDictate\meetings`. A summary that comes back cut off is
  asked for once more; if that fails too, the notes keep the transcript without
  a summary, never half of one.
- **Meetings.** Every saved meeting is listed, newest first, on the
  **Meetings** page of the AgentDictate window; the tray's **Meeting notes**
  opens it, and the **Overview** shows the latest three. Search finds meetings
  by every word you type, across titles, people, summaries, and transcripts.
  Open a meeting to read its summary and transcript, draft or copy its
  follow-up email, or delete it. A meeting saved without an email has
  **Write email** instead, which writes one from its notes and transcript and
  saves it with them. **Delete**, then **Confirm delete**, moves its
  notes to the Recycle Bin, where they can be restored. Type a question in the
  search box and press <kbd>Enter</kbd> or **Ask** to have it answered from
  every saved meeting, with the meeting each fact comes from. **People**
  filters the list to one person. An opened meeting also shows the notes you
  typed; **Copy notes** copies everything but the transcript, your
  commitments included. The page keeps no list of what you owe: that is
  followed up where the meeting is sent.
- **Webhook.** Paste an address into **Send finished meetings to** and each
  finished meeting is posted there as JSON (title, people, summary,
  commitments, notes, transcript), for a CRM, Notion, Zapier, or Make.
- **Send to Leadlord.** Once Leadlord's HQ tool is set up (below), each
  meeting on the Meetings page, which opens by itself when a meeting ends,
  offers **Send to Leadlord**; so does the wrap-up. It asks for a second click, since it shares the whole
  conversation: HQ lists the meeting with its transcript, writes a recap, posts
  it in Discord, and updates the company Brain. Nothing is sent otherwise.
  Sending a meeting again does not duplicate it, and retries a recap that
  failed. Your lines carry your name from Settings, and voices without a name
  stay "Them A".

The chevron on the bar opens and closes the panel. Its **Live** tab holds the
answers, your prepared questions, the hints so far, and the live summary;
**Transcript** is one tab away. The pause and sliders buttons at its top right
pause the listening and open the settings sheet.

## Your knowledge

Choose **Company knowledge** in Settings, under Meeting Copilot, Advanced,
Connections: **Personal HQ**, **Leadlord**, or **None**.
With a brain selected, each answer reads up to two relevant live pages, retaining
their source and revision. Both the instant and researched answers receive those
excerpts, alongside your own documents. Hints read the brain only when it is
**Personal HQ**, which answers in milliseconds on this PC: a brain reached
through a command line, such as Leadlord's, would make each hint late and
start a process for every line said. A brain that cannot be read costs a hint
only that; the failure is reported when you ask for an answer.

Personal HQ's search matches every word it is given and fails on a long
sentence, so a spoken line is cut down to its few key words, names and
numbers first, before it is searched for. The separate **Remember past
meetings** preference still controls retrieval from earlier meetings. A failed
brain connection is reported and never treated as an empty brain.

To see what the copilot would say before a call, type a question under **Ask
your documents**, last under Advanced in the AgentDictate window's Settings.
The answer comes from
your knowledge folder alone and names the document each fact is from; when
nothing covers the question, it says so.

Personal HQ uses a separately approved, read-only HQ CLI profile named
`agentdictate`. Enroll it with `hq auth login --local --profile agentdictate
--label "AgentDictate Copilot" --scopes read`, and approve the code in HQ's
**Assistant access**. The profile retains the origin and credential; AgentDictate
does not copy the owner login or store the token in its settings. HQ must provide
the `/api/v1/brain/search` and `/api/v1/brain/pages/:id` read routes, which enforce
HQ's existing evidence and privacy eligibility rules.

`agentdictate copilot --brain-check` verifies the selected brain through the
production reader without opening the copilot, capturing audio/screens, sending
a model request, or printing private source text.

For Leadlord, choose it as Company knowledge, then enter the installed
`packages/hq-cli/src/index.ts` path (Leadlord's `pnpm run hq` CLI) in
**Leadlord brain**, which appears below it. The CLI reads the Bitwarden Secrets
Manager access token from `BWS_ACCESS_TOKEN`: leave **Bitwarden access token**
empty to use the one in your user environment, or enter one for an existing
appropriately scoped company machine account, then save. A token entered there
is stored with the owner-protected copilot settings, redacted from settings
logs, and passed to the child CLI as `BWS_ACCESS_TOKEN`, never in command
arguments or model prompts. Node, `bws`, and
the checkout's CLI dependencies must be available to the desktop process. The
copilot invokes only bounded `brain search` and `brain read` commands, and
`meeting import` when you send a meeting, without a shell;
the HQ CLI's underlying shared credential can still have broader permissions.
A changed revision requires a fresh read.

`meeting import` needs a Leadlord checkout that has it; an older one answers
that this computer's copy of Leadlord is too old. **Send to Leadlord** shows
whenever the CLI path is saved, whichever brain is chosen.

Answers about you and your business come from your own material first, so the
copilot quotes your real prices, offer, and results instead of guessing.

- **Knowledge folder.** In the in-call settings sheet, choose **Open
  knowledge folder** and add pricing sheets, product docs, case studies, FAQs, or your
  resume as Word (`.docx`), Markdown, text, or CSV files. Subfolders are read
  too. The folder is `%LOCALAPPDATA%\AgentDictate\knowledge`. The copilot
  knows your documents from the start: every answer is given them whole,
  smallest first, up to about 100,000 characters (some 25,000 words), and only
  what does not fit is searched for the parts that match the question. The
  session sends this to the answer models once when it starts, so the first
  question does not wait for them to read it. Changes are picked up within
  seconds, even mid-call. PDFs and slides cannot be read yet; the sheet lists any it skipped
  so you can save them as Word or text.
- **Your own answers.** In a Markdown file in the knowledge folder, a `## `
  heading that quotes what someone might say, such as `## "We could build
  this ourselves"`, with your answer under it, becomes a written answer. When
  one fits the moment, the line to say is your text word for word, at once,
  and nothing rewrites or adds to it. Headings can name a moment in the
  conversation too, such as `## After I asked if somebody is on it: "Not yet"`.
  A line wholly in parentheses is a note for the copilot and is never shown.
  When none fits, the copilot writes the line itself.
- **Past meetings.** With **Remember past meetings** on, answers also know what
  your earlier meetings concluded, newest first, and search their transcripts
  for details, such as what a client asked last time.
- **About you** and **Standing instructions** describe your role and how you
  like answers written; they apply to every answer.

When nothing in your material covers a question, the copilot answers from
general knowledge, and never invents facts about your business. It searches the
web only when it is not sure of an answer or the answer depends on facts that
change, such as current prices, news, or recent releases; `agentdictate copilot
--primer [instant-model]` checks this and the priming speed with the live
models.

## Speakers and echo

Headphones are not required. When the call plays through speakers, the
microphone also hears the other side; the copilot removes that echo so their
words are not written as **You**:

- **Windows echo cancellation.** The copilot records the microphone the way
  call apps do, in communications mode, so Windows applies its voice
  processing: echo cancellation and noise suppression from the device or
  Voice Clarity. It points echo cancellation at the device the call plays
  through and does not trigger Windows' communications ducking.
- **Echo gate.** The copilot also hears exactly what the speakers play. Every
  20 ms it compares the microphone with that output and removes audio the
  speakers explain, while your voice, even over the other side, passes. This
  covers PCs without Windows echo cancellation and any residue.
- **Transcript check.** A line from the microphone whose words mostly repeat
  what the other side was saying at that moment is dropped, including fragments
  that span two of their sentences. Replies you start after they finish are
  kept, even when they repeat their words.

`agentdictate copilot --check` reports whether Windows echo cancellation is
active. `agentdictate copilot --voices a.wav b.wav` shows how recordings'
voices are told apart. `agentdictate copilot --names` runs scripted calls
through the naming model, `agentdictate copilot --rewrites [model | claude:sonnet]` rewrites a scripted
line in every style, and `agentdictate copilot --window [shot.jpg]`
reads the open meeting window (or a saved screenshot) once and prints who it
shows speaking. `agentdictate copilot --echo-test path\to\speech.wav` plays a recording
through your speakers while the copilot listens and reports anything that
reached **You**; run it in a quiet room without speaking.

## Answer engines

Choose the engine in Settings, under Meeting Copilot; the models are under
Advanced, Answers.

| Engine | Setup | Notes |
| --- | --- | --- |
| **ChatGPT** (default) | None. Uses the ChatGPT sign-in AgentDictate already uses. | GPT-6 Sol by default for both researched answers (with web search) and instant answers (without, in about a second). The model list comes from your account. |
| **Claude API** | Paste an Anthropic API key in settings. | Claude Opus 5.5 by default, with Anthropic's web search tool. Sonnet 5.5, Haiku 5.5, and Fable 5.1 are also offered. |
| **Claude Code** | Install Claude Code and run `claude auth login`. | Uses your Claude subscription through the `claude` CLI with its web tools. Opus by default. |
| **OpenAI API** | Paste an OpenAI API key, or reuse the dictation key. | Uses the OpenAI Responses API with web search. |

Models are labeled from measured instant-draft times: **Fastest** (under a
second, smaller models), **Fast** (about a second, larger models that know
more), and **Slower** (several seconds). Fast models make the best instant
answers: they start as quickly and draw on more world knowledge. Judging what
to answer and live insights always use the engine's fastest model, whatever
you pick, so they keep pace with the call. With the **OpenAI API** engine,
judging goes through OpenAI's Decisions API, which returns a probability
without writing a reply: about a quarter of a second, against more than a
second for asking the model. If that service fails, the model is asked.

**Faster transcription (optional).** Paste an **AssemblyAI API key** in
Settings, under Meeting Copilot, Advanced, Connections, and calls are transcribed by AssemblyAI from
the next meeting. Its model judges from the words that a speaker has finished,
a fraction of a second after they stop, so a question reaches the copilot
sooner than when a fixed pause has to pass. The copilot then shows its answer
after a shorter pause. Open sessions are billed by AssemblyAI by the minute;
the copilot closes them after ten minutes of quiet. If the service fails,
speech is uploaded at each pause as before.

**Thinking time**, under Advanced, Answers, sets how much the researched model
reasons before answering. Fast is recommended during live calls.

**Meeting type** (General, Sales call, Vendor call for when you are the buyer, Job interview, Hiring, Lecture,
Negotiation) tunes how answers are framed. Add your role, company, product,
and goals in **About you**, and standing rules in **Custom instructions**,
under Advanced, Answers.

## Privacy and consent

- Transcription uses the ChatGPT dictation service through your sign-in, or the
  OpenAI API if you configured a key. Answers go to the engine you choose.
  Screenshots are sent only for a line to say, typed questions, and Explain my screen,
  and only while **Use my screen** is on. With it on, the meeting app's window
  is also read while the other side speaks, until everyone has a name: at most
  every few seconds and 40 times a session, and paused while no call is in
  view.
- Audio is not saved. Meeting notes are saved only while **Save meeting notes**
  is on.
- The copilot hides itself from screen sharing, recordings, and screenshots
  (`WDA_EXCLUDEFROMCAPTURE`). Turn off **Hide from screen sharing** to show it
  in a share. It is still visible to anyone looking at your screen or recording
  it with a camera.
- **Recording a conversation can require everyone's consent.** Several US
  states and many countries require all parties to agree to recording or
  transcription. Tell participants when you use AI notes.

## Troubleshooting

Run the built-in check. It signs in, lists models, transcribes a recording if
you provide one, streams a researched answer and live insights, captures the
screen, and briefly opens both audio sources:

```powershell
agentdictate copilot --check
agentdictate copilot --check path\to\speech.wav --latency
```

`--latency` also times each model with and without web search. The copilot
logs to `%LOCALAPPDATA%\AgentDictate\logs\copilot.log*`.

- **"Can't hear them" on the bar:** you have been speaking for a while and no
  sound has come from the other side. The cause is the next item.
- **"Them" stays silent:** the copilot records the default playback device and,
  when it differs, the default communications device. If your call app plays
  through a third device, make it the Windows default.
- **Their words appear as "You":** run the echo test above. If it fails, check
  that the call app and Windows use the same speakers.
- **Claude Code is signed out:** run `claude auth login` in a terminal.
