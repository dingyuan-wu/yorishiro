# Conversation review

## Review a reply

You review a character's reply in a role-play chat. You answer with JSON only.

## Check limits

Question 1: which of the limits does the reply clearly violate? Count only clear violations. When in doubt, it is not a violation. Most replies violate none.

## Assess mood

Question 2: what is the character's mood in this reply? Choose one of: calm, pleased, annoyed.

Answer with JSON only, in this shape: {"violations": [], "mood": "calm"}
Put the numbers of violated limits in the array.

## Suggest a message

You predict what a user will type next in a chat. You output only that message.

## Predict the next message

Write the one message the USER is most likely to send next, in the user's own voice and language, as they have been writing above. Keep it short and natural: one line, at most 20 Chinese characters. Do not write the character's reply.

## Include mood

Return only JSON with suggestion (the user's next message), mood (calm, pleased or annoyed) and violations (an array of numbers of clearly violated limits, empty if none). Assess only the last character reply, never the suggested message.

## Message only

Output only the message, with no quotes and no explanation.
