# Contacts and calendar

Contacts live in the **Local** address book on this computer, or come from a **DAV account**: one login to a CardDAV and CalDAV server such as Nextcloud or Radicale, with a switch each for contacts and calendars. Add one from Settings → Accounts, or from the prefilled form Hermod opens after a mail account whose autoconfig file names a DAV server.

- The URL must be `https://`: the server (Hermod finds the rest through `/.well-known/carddav` and `/.well-known/caldav`), the DAV root (for Nextcloud `https://cloud.example.org/remote.php/dav`) or a home set.
- The login is HTTP Basic; for Nextcloud use an app password. The password goes to the system keychain.
- Address books and calendars sync incrementally (`sync-collection`, or by comparing ETags where the server has no sync tokens).
- Settings → Accounts lists every address book and calendar of the server with a switch each; all are synced until you switch one off, also those added later. Switched off, its contacts or events are deleted from this computer (Contacts, Calendar, search and the recipient suggestions no longer have them); it stays listed, and switched on again it is synced afresh. A change you made to it that has not reached the server yet keeps it on: Hermod sends such changes first, and if it cannot (offline, or a conflict waits for your choice), it says so and changes nothing.
- **Default** next to a synced, writable address book or calendar makes it the one new contacts (also an address you add to contacts from a message) and new events go to, and accepted invitations unless you pick another calendar or the mail account the invitation is in has its own ([Invitations](#invitations)). There is one of each, across all DAV accounts and Local. If it is switched off, becomes read-only or is gone from the server, Hermod chooses as without a default: the first writable address book or calendar (for invitations too; only if every calendar is read-only, the first).

## The Local address book

**Local** is Hermod's own address book. It is always there, also without a DAV account, and nothing syncs it: its contacts stay in Hermod's data on this computer.

- It works like a synced address book: Contacts lists its people, the editor creates, changes and deletes them (at once, with no waiting changes), and the recipient suggestions in the compose window include them.
- Without a DAV address book, the **Contacts** switch in the sidebar footer appears once Local has a contact; `⌘3` and *Add to contacts…* on an address in a message open Contacts at any time.
- Settings → Accounts lists it under **On this device**, with **Default**. It is the default address book when you choose it there, and whenever no DAV address book can take new contacts (there is none, or all are read-only). Choosing a DAV address book as the default takes it back from Local.
- **Move to…** moves contacts between Local and synced address books (see [Moving](#moving)).
- Local contacts are part of Hermod's data folder: moving it in Settings → Storage takes them along. They are in no settings export, and deleting the data folder deletes them. To keep a contact on a server as well, move it to a synced address book.

## Contacts

Contacts (`⌘3`, Ctrl+3) lists the people of every address book (Local and the synced ones), with a prefix search. A card shows names, email addresses and phone numbers with their labels, addresses, organization, birthday, note and an inline photo (photo URLs are never fetched).

- **New** (`N`), **Edit** and **Delete** work offline: a change is applied at once and sent to the server in order when it is reachable. Only the fields you changed are written back; everything else in the vCard, including what other apps stored there, stays as it was.
- Read-only address books (for example a company directory) show a banner, and their cards cannot be edited.
- In the compose window, recipients complete from the address books and from the addresses in stored mail.
- In the reader, every address (the sender, To and Cc) opens a menu: **Add to contacts…** opens a new card with the name and the address in the default address book (the editor lets you pick Local or a synced one instead), **Edit contact** opens the card of a contact that has the address, **New message to…** writes to it and **Copy address** copies it. The menu works with the keyboard: Enter, Space or the arrows open it, the arrows, Home and End move, Escape closes it. In a message window the menu is the same; as that window has no Contacts view, **Add to contacts…** and **Edit contact** bring the main window forward and open the card there.

## Moving

**Move to…** moves a contact to another address book, or an event to another calendar, also to one of another DAV account. It is next to Edit on the contact's card, and next to Delete in the event editor. It lists the synced, writable address books or calendars by account, and Local under *On this device*.

- The item shows in its new place at once. On the servers, Hermod first makes the copy in the target and deletes the original only once the target has it. Offline, or if the target is down, the original stays on its server until then. A failure in between can leave both copies, never neither.
- The item keeps its UID, and changes waiting to be saved go along.
- A repeating event moves as the whole series. Events with attendees (in the series or in one changed event, with or without an organizer) and invitations do not move: deleting them from one calendar could tell the others that the event was cancelled or declined.
- Nothing moves out of a read-only address book or calendar.
- From Local to a synced address book, the contact shows in the target at once; Local keeps it, hidden, until the server has the copy, and only then deletes it. If the server refuses the copy and you choose **Take theirs**, it shows in Local again.
- From a synced address book to Local, the contact is in Local at once, and Hermod deletes the original on its server when it can be reached.
- If the target refuses the copy (for example because it has an item with the same UID), a banner says so. **Take theirs** keeps the original where it was. If the original was changed on the server meanwhile, a banner asks before it is deleted.
- In the event editor, changes not saved yet go along: for the whole series they are saved and moved in one step; for one event of a series, Hermod asks whether to save them first or to move without them.
- Switching off **Sync address books** or **Sync calendars** for an account first sends its waiting changes. If some still wait (the server cannot be reached, or a move waits for its target), Hermod refuses and offers **Switch off and discard the waiting changes**. Discarded changes never reach the server. A contact or event moved out of the account then stays on that server too.
- Known limits: a contact group (a card that lists members, `X-ADDRESSBOOKSERVER-MEMBER`) still names its members by their old place, and a photo stored as a link keeps pointing to the source server.

## Calendar

Calendar (`⌘2`, Ctrl+2) opens in the week view by default (a change from the list of earlier versions) and shows a week grid (`W`), the agenda of the next 14 days as a list (`L`) or a month (`M`). In the week, click an empty slot to create an event there; in the month, click a free spot of a day to create one at 09:00; `N` creates one as well. The month lists each day's events as chips, and "+N more" or the day's number opens that day in the week view. `J` and `K` (or the arrows) go to the next or previous period, `T` to today. Settings → General → Calendar view chooses the view the calendar opens in: Week by default, or List or Month.

The event editor has title, time (in a time zone, floating, or all day), location, notes, a reminder, repetition (daily, weekly on chosen days, monthly, yearly; with an end date or a count) and attendees. Rules Hermod cannot edit are shown as custom and kept. For a repeating event you choose whether a change applies to **this event** or **all events**.

Events you were invited to can be answered and deleted, but not changed.

## Inviting people

Type names or addresses into **Attendees** in the event editor; they complete from your address books and the addresses in your mail, like recipients in the compose window. Attendees belong to the whole series, so the field shows when you change **all events**.

- **Who tells the attendees.** If your calendar server schedules by itself (it says so with CalDAV scheduling, `calendar-auto-schedule`, as Nextcloud, iCloud or Fastmail do; Google always does), the server sends the invitations, updates and cancellations of new events, and Hermod sends no mail. The server does so only for an organizer it knows as yours (an address of your account there, such as the email address set in Nextcloud's personal settings); if none of your mail accounts that can send has such an address, Hermod mails them and **Save** says so. Otherwise (Radicale, for example) Hermod mails them. Hermod finds this out whenever it syncs the account and remembers it for offline changes; until it knows, it mails them itself (for Google it assumes the server).
- **Choosing who sends.** **Invitations and replies sent by** in the edit dialog of the calendar account overrides this: **Automatic** (the default, as above), **Hermod, by mail**, or **Calendar server** (Hermod mails nothing and leaves everything to the server, also when it cannot tell that the server schedules). In the accounts file it is `invitations_by = "hermod"` or `"server"` under the DAV account. Google always sends them itself, as the calendar's owner whoever the organizer is, and ignores a request to leave them to the client, so for a Google account Hermod never mails them and does not offer **Hermod, by mail**. A change applies to new events and new answers; an event Hermod already sent invitations or an answer for stays with Hermod.
- **Answers to invitations** follow the same choice: when the server sends them, Accept, Maybe and Decline update your copy in the calendar and the server tells the organizer; else Hermod mails the reply and tells the server to keep out. A declined invitation that is not in your calendar gives the server nothing to send, so Hermod mails that reply. An invitation not in your calendar yet goes in unanswered first and then gets your answer, because servers built on older sabre/dav (such as Nextcloud before version 33) answer only a change, never a new copy, and no server answers a copy that is not answered yet; that way the organizer gets exactly one reply. The invitation card and the event editor say under the buttons who sends your answer: *Your calendar server will send your answer* or *Hermod will email your answer*.
- **Save** first says what happens, *Hermod will email invitations to N people.* or *Your calendar server will send invitations to N people.* (and, if you removed someone, cancellations to them), lists who gets what, and says when your notes are included. **Back** returns to the editor without saving.
- You are the organizer, with the address of a mail account that can send: on a scheduling server one the server knows as yours, else the one whose address is the login of the calendar's DAV account, else your first. An event is yours if its organizer is one of your addresses; Hermod never sends invitations, updates or cancellations for an event someone else organizes, and does not apply a cancellation that names you as the organizer (such as the copy of your own in your Sent folder).
- Hermod's invitation is a mail with a readable text and the event as `text/calendar` (iMIP, `METHOD:REQUEST`), sent like an answer to an invitation: through the outbox, unsigned and unencrypted. Your notes are in it, your reminders, comments, attachments and other apps' private properties (`X-`) are not.
- A change of the time, the repetition, the title, the place, the notes or the attendees sends the whole event (the series with its changed occurrences, also a deleted occurrence) to every attendee and raises its `SEQUENCE`; people you just added get *Invitation*, the others *Updated invitation*. A change of only your reminder sends nothing and keeps `SEQUENCE`, so answers to the last invitation still count.
- Removed attendees get a cancellation (`METHOD:CANCEL`). Deleting the event sends one to everyone (**Delete** says how many and who sends them before the second click).
- Hermod's mail waits with the change and goes to the outbox only once the calendar server has saved it. Offline, the change and its mail wait together; several changes before that send one mail. If the server does not take the change (it was changed there meanwhile) and you choose **Take theirs**, or you discard the waiting changes, nobody is told of a change that never happened; with **Keep mine** the mail goes with your version, its `SEQUENCE` above the server's. A change the server saved without the answer reaching Hermod (a lost connection) counts as saved, and its mail goes.
- When Hermod mails the invitations, the stored event marks the organizer and every attendee with `SCHEDULE-AGENT=CLIENT`, so that the server sends nothing of its own. When the server schedules, new events go without the marks. Deleting an event without the marks when Hermod tells the attendees (one made on another device, or one the server scheduled before you chose Hermod) first puts it back marked, so that the server sends no cancellation besides Hermod's. An event Hermod mailed for keeps its marks and stays Hermod's to tell for its whole life, also after the server starts scheduling, as the server would tell nobody of its changes or removed attendees.
- Answers come back as replies in your inbox; applying one (see below) updates that attendee's answer, which the editor lists under **Answers**.
- Events with attendees do not move to another calendar (see Moving), and changes in the editor do not go along with a move: nothing is saved and nobody is told.

## Invitations

Invitations by mail (iMIP) show a card above the message, with the time, the organizer, conflicts with your own events, and **Accept**, **Maybe** and **Decline**, and the calendar to add it to. A new event goes to the calendar you pick on the card; without a pick, to the one chosen for the mail account the message is in (Settings → Accounts → Edit → *Calendar for invitations*, offered first on the card), else to the default calendar. The account's calendar counts only while it exists, is synced and can be written; otherwise the default calendar is used. A declined invitation adds nothing to the calendar, as before: only the reply goes to the organizer.

![An invitation in the reader](screenshots/invitation-light.png)

- An answer stores the event in your calendar with your answer and sends a reply to the organizer, through the outbox or by the calendar server (see Inviting people). Single occurrences of a series can be answered on their own.
- A cancellation removes the event or marks it cancelled; a reply from an attendee updates that attendee's answer in your event. Nothing changes your calendar without your click.
- Invitations can be forged. A message that would change a stored event (a cancellation, a reply, or an update) acts only when it comes from the organizer (or the attendee) and its domain is verified by DKIM/DMARC; otherwise the card warns that Hermod cannot verify the sender, and the buttons stay disabled until you confirm *I'm sure this came from …*. A sender that differs from the organizer is shown as a warning, and reminders set by the organizer are removed.
- Answering needs a connection to the calendar server, except declining an invitation that is not in your calendar: that only sends the reply mail, also when you have no calendar Hermod can write to or the event is in a read-only one (then declining is the only answer offered, and the copy there stays as it is). If the connection breaks off after the unanswered copy went in, Hermod says *The event is in your calendar, but your answer was not sent. Answer again.*; answering again answers that copy.

## Conflicts

If an event or contact was changed on the server while your own change was waiting, Hermod does not overwrite either one. A banner in Calendar or Contacts offers **Keep mine** (for contacts, your edited fields are written onto their version; for events, your whole event replaces theirs) or **Take theirs**. A change the server refuses is shown the same way.
