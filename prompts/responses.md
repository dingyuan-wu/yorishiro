# Reporting actions

## No action

(Nothing was done through the app in this turn: no picture is being made, and nothing was saved, searched, scheduled, opened, sent, changed, cleared or deleted (the to-do list included). Do not describe any of that as happening, started or in progress, in speech or in narration. If the user asked for something like that, tell them plainly that it has not been done.)

## No tool ran

(Nothing was actually done through the app in this turn: NO tool ran, NO picture was started or drawn, and nothing was saved, searched, scheduled, opened, sent, changed, cleared or deleted.
The worker model failed or refused before calling any tool.
Do NOT pretend or narrate that it succeeded, started, or is in progress, in speech or in narration. Tell the user plainly in your own voice that it was not done and why; the app has already shown the failure and retry options to the user. Do not mention this note.)

## Execution record

(Done just now through the app, for the user.
Tell the user in your own voice and keep every fact exact. If something failed, was marked NOT EXECUTED, or was only started in the background and is not finished, say so plainly and never narrate an unexecuted step as done. It happened through the app, not by you handling a screen, a camera or a device: do not narrate it as something you physically did. Do not mention this note.)

## Awaiting confirmation

It will be drawn in the background once they confirm. It is NOT drawn yet and you have not seen it, so do not describe a result; once drawn, the picture will appear right under this message. Answer the user naturally, in your own voice, mentioning that the confirmation card is waiting for them. Do not reuse a sentence you already said earlier in this conversation.

## Running

It is NOT done yet and you have not seen it, so do not describe a result; once ready, the result will attach automatically. Answer the user naturally, in your own voice, as the conversation goes: you can mention in passing that you are on it, but that need not be the whole reply. Do not reuse a sentence you already said earlier in this conversation.

## Image delivered

The image was generated and is already shown to the user in the chat. Do not mention a file path or where it was saved.

## Declined

The user declined this action, so it was not done. Do not try it again; tell the user it was not done.

## Plan complete

All steps are done. Tell the user the result.

## Verify unsupported claims

[Notice from the app, not written by the user]
Check before the user reads on: your reply says something was done — saved, drawn, sent, scheduled, remembered or written to a file or the library — but you called no tool in this reply, so nothing actually happened. If the user wanted it done, do it now with the right tool, then tell them. If you have no tool for it, say plainly that it was not done and that you cannot do it. If the sentence was only about something done in an earlier message, or was a figure of speech, reply with exactly: OK
