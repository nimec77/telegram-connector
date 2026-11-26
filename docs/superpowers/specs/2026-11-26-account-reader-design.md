# Account settings and channel messages

The approved account design has a blue connection header with a folded paper plane, a persistent connection status, and two sections. Account settings opens first. Its client permission summary, grant editor and paginated joined channel directory use the existing owner endpoints. The link flow shows the phone number, Telegram code and optional password in sequence. Unlinking requires confirmation, and retired sessions that need attention identify the action in Telegram.

Channel messages lists channels readable by the browser client. The owner selects channels to combine their recent posts into one newest-first feed, grouped by UTC date. Each post shows its source, time, text and any attachment type. Loading older messages uses a separate cursor per channel. Selecting channels changes only the view. The account’s owner directory and the permissions of another client do not confer read access on the browser.

Both views stack on compact screens and support keyboard interaction. The hosted page embeds its assets, renders Telegram strings as text, and loads private data only through authenticated same-origin routes. Changes to authorization, account generation or session lifetime invalidate obsolete on-screen data and pending work.
