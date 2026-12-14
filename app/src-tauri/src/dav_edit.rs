//! Commands of the contacts view and the event editor: listing, reading, creating, changing
//! and deleting contacts and events (saved here at once, on the server through the DAV
//! account's queue), answering an invitation from the calendar, and settling the changes the
//! server did not take.

#![expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects `State` and deserializes arguments by value; commands cannot take references"
)]

use crate::error::CommandResult;
use crate::state::AppState;
use hermod_engine::{AddressBookId, CalendarId, ContactId, EventId};
use hermod_protocol::{
    AddressBookSummary, ConflictChoice, ContactCard, ContactDetails, ContactListEntry, DavConflict,
    EventDetails, EventDraft, InvitationPlan, InvitationResponse, OccurrenceRef,
};
use tauri::State;

/// The contacts of every address book, or (`query`) those whose name or address has words
/// starting with its words.
#[tauri::command]
pub(crate) async fn list_contacts(
    state: State<'_, AppState>,
    query: Option<String>,
) -> CommandResult<Vec<ContactListEntry>> {
    Ok(match query.as_deref().map(str::trim) {
        Some(query) if !query.is_empty() => state.engine.find_contacts(query).await,
        _ => state.engine.contact_list().await,
    }?)
}

/// The Local address book (on this device only), with whether new contacts go there.
#[tauri::command]
pub(crate) async fn local_address_book(
    state: State<'_, AppState>,
) -> CommandResult<AddressBookSummary> {
    Ok(state.engine.local_address_book().await?)
}

/// The contact that has `address` among its addresses, if any.
#[tauri::command]
pub(crate) async fn contact_by_address(
    state: State<'_, AppState>,
    address: String,
) -> CommandResult<Option<i64>> {
    let found = state.engine.contact_by_address(&address).await?;
    Ok(found.map(|id| id.0))
}

/// The contact with the fields the editor shows.
#[tauri::command]
pub(crate) async fn contact_details(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<ContactDetails> {
    Ok(state
        .engine
        .contact_details(ContactId(id))
        .await?)
}

/// The contact's inline photo (a `data:` URL), for its row of the list.
#[tauri::command]
pub(crate) async fn contact_photo(
    state: State<'_, AppState>,
    id: i64,
) -> CommandResult<Option<String>> {
    Ok(state
        .engine
        .contact_photo(ContactId(id))
        .await?)
}

/// Creates a contact in the address book; returns its id.
#[tauri::command]
pub(crate) async fn create_contact(
    state: State<'_, AppState>,
    address_book: i64,
    card: ContactCard,
) -> CommandResult<i64> {
    Ok(state
        .engine
        .create_contact(AddressBookId(address_book), &card)
        .await?
        .0)
}

/// Writes the editor's fields into the contact.
#[tauri::command]
pub(crate) async fn update_contact(
    state: State<'_, AppState>,
    id: i64,
    card: ContactCard,
) -> CommandResult<()> {
    Ok(state
        .engine
        .update_contact(ContactId(id), &card)
        .await?)
}

/// Deletes the contact (after the user confirmed it).
#[tauri::command]
pub(crate) async fn delete_contact(state: State<'_, AppState>, id: i64) -> CommandResult<()> {
    Ok(state
        .engine
        .delete_contact(ContactId(id))
        .await?)
}

/// Moves the contact into another address book, also one of another account; returns its new
/// id.
#[tauri::command]
pub(crate) async fn move_contact(
    state: State<'_, AppState>,
    id: i64,
    address_book: i64,
) -> CommandResult<i64> {
    Ok(state
        .engine
        .move_contact(ContactId(id), AddressBookId(address_book))
        .await?
        .0)
}

/// The event, or one occurrence of it, with the fields the editor shows.
#[tauri::command]
pub(crate) async fn event_details(
    state: State<'_, AppState>,
    event: i64,
    occurrence: Option<OccurrenceRef>,
) -> CommandResult<EventDetails> {
    Ok(state
        .engine
        .event_details(EventId(event), occurrence)
        .await?)
}

/// Creates an event from the editor's fields; returns its id.
#[tauri::command]
pub(crate) async fn create_event(
    state: State<'_, AppState>,
    draft: EventDraft,
) -> CommandResult<i64> {
    Ok(state
        .engine
        .create_event(&draft)
        .await?
        .0)
}

/// Changes the whole event (`occurrence` None) or one occurrence of it.
#[tauri::command]
pub(crate) async fn update_event(
    state: State<'_, AppState>,
    event: i64,
    occurrence: Option<OccurrenceRef>,
    draft: EventDraft,
) -> CommandResult<()> {
    Ok(state
        .engine
        .update_event(EventId(event), occurrence, &draft)
        .await?)
}

/// The mail saving the editor's fields (`draft`), deleting one occurrence (`draft` None) or
/// deleting the event (both None) would send to the attendees of the user's own event, for
/// the user to confirm first.
#[tauri::command]
pub(crate) async fn event_invitation_plan(
    state: State<'_, AppState>,
    event: Option<i64>,
    occurrence: Option<OccurrenceRef>,
    draft: Option<EventDraft>,
) -> CommandResult<InvitationPlan> {
    Ok(state
        .engine
        .invitation_plan(event.map(EventId), occurrence, draft.as_ref())
        .await?)
}

/// Deletes the whole event (`occurrence` None) or one occurrence of it.
#[tauri::command]
pub(crate) async fn delete_event(
    state: State<'_, AppState>,
    event: i64,
    occurrence: Option<OccurrenceRef>,
) -> CommandResult<()> {
    let event = EventId(event);
    Ok(match occurrence {
        Some(occurrence) => {
            state
                .engine
                .delete_event_occurrence(event, occurrence)
                .await
        }
        None => state.engine.delete_event(event).await,
    }?)
}

/// Moves the event (a repeating one as the whole series) into another calendar, also one of
/// another account; returns its new id.
#[tauri::command]
pub(crate) async fn move_event(
    state: State<'_, AppState>,
    event: i64,
    calendar: i64,
) -> CommandResult<i64> {
    Ok(state
        .engine
        .move_event(EventId(event), CalendarId(calendar))
        .await?
        .0)
}

/// Answers the invitation in the calendar, for the series or one occurrence.
#[tauri::command]
pub(crate) async fn respond_to_event(
    state: State<'_, AppState>,
    event: i64,
    occurrence: Option<OccurrenceRef>,
    response: InvitationResponse,
) -> CommandResult<()> {
    Ok(state
        .engine
        .respond_to_event(EventId(event), occurrence, response)
        .await?)
}

/// The changes to contacts and events the servers did not take.
#[tauri::command]
pub(crate) async fn dav_conflicts(state: State<'_, AppState>) -> CommandResult<Vec<DavConflict>> {
    Ok(state.engine.dav_conflicts().await?)
}

/// Settles a change the server did not take the user's way.
#[tauri::command]
pub(crate) async fn resolve_dav_conflict(
    state: State<'_, AppState>,
    id: i64,
    choice: ConflictChoice,
) -> CommandResult<()> {
    Ok(state
        .engine
        .resolve_dav_conflict(id, choice)
        .await?)
}
