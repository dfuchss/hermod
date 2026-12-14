//! Typed wrappers of the contacts and event editing commands.

use crate::tauri::call;
use hermod_protocol::{
    AddressBookSummary, ConflictChoice, ContactCard, ContactDetails, ContactListEntry,
    DavAccountSummary, DavConflict, EventDetails, EventDraft, InvitationPlan, InvitationResponse,
    OccurrenceRef,
};
use serde::Serialize;

pub(crate) async fn list_dav_accounts() -> Result<Vec<DavAccountSummary>, String> {
    call("list_dav_accounts", ()).await
}

#[derive(Serialize)]
struct ConfirmRedirectArguments<'a> {
    account: &'a str,
    target: &'a str,
    password: &'a str,
}

/// Uses the address the account's discovery was redirected to, `target`, as its URL: the
/// backend refuses it if the redirect is another one by now, asks the user in a window of its
/// own, and wants the password typed again for a new server.
pub(crate) async fn confirm_dav_redirect(
    account: &str,
    target: &str,
    password: &str,
) -> Result<(), String> {
    call(
        "confirm_dav_redirect",
        ConfirmRedirectArguments {
            account,
            target,
            password,
        },
    )
    .await
}

#[derive(Serialize)]
struct ListContactsArguments<'a> {
    query: Option<&'a str>,
}

/// Every contact, or those matching `query` (name or address words starting with its words).
pub(crate) async fn list_contacts(query: &str) -> Result<Vec<ContactListEntry>, String> {
    let query = Some(query.trim()).filter(|query| !query.is_empty());
    call("list_contacts", ListContactsArguments { query }).await
}

/// The Local address book (on this device only).
pub(crate) async fn local_address_book() -> Result<AddressBookSummary, String> {
    call("local_address_book", ()).await
}

#[derive(Serialize)]
struct AddressArgument<'a> {
    address: &'a str,
}

/// The contact that has `address` among its addresses, if any.
pub(crate) async fn contact_by_address(address: &str) -> Result<Option<i64>, String> {
    call("contact_by_address", AddressArgument { address }).await
}

#[derive(Serialize)]
struct IdArgument {
    id: i64,
}

pub(crate) async fn contact_details(id: i64) -> Result<ContactDetails, String> {
    call("contact_details", IdArgument { id }).await
}

/// The photo of a contact (a `data:` URL), if it has one.
pub(crate) async fn contact_photo(id: i64) -> Result<Option<String>, String> {
    call("contact_photo", IdArgument { id }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateContactArguments<'a> {
    address_book: i64,
    card: &'a ContactCard,
}

pub(crate) async fn create_contact(address_book: i64, card: &ContactCard) -> Result<i64, String> {
    call(
        "create_contact",
        CreateContactArguments { address_book, card },
    )
    .await
}

#[derive(Serialize)]
struct UpdateContactArguments<'a> {
    id: i64,
    card: &'a ContactCard,
}

pub(crate) async fn update_contact(id: i64, card: &ContactCard) -> Result<(), String> {
    call("update_contact", UpdateContactArguments { id, card }).await
}

pub(crate) async fn delete_contact(id: i64) -> Result<(), String> {
    call("delete_contact", IdArgument { id }).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MoveContactArguments {
    id: i64,
    address_book: i64,
}

/// Moves the contact into another address book; returns its new id.
pub(crate) async fn move_contact(id: i64, address_book: i64) -> Result<i64, String> {
    call("move_contact", MoveContactArguments { id, address_book }).await
}

#[derive(Serialize)]
struct EventArguments {
    event: i64,
    occurrence: Option<OccurrenceRef>,
}

pub(crate) async fn event_details(
    event: i64,
    occurrence: Option<OccurrenceRef>,
) -> Result<EventDetails, String> {
    call("event_details", EventArguments { event, occurrence }).await
}

#[derive(Serialize)]
struct DraftArgument<'a> {
    draft: &'a EventDraft,
}

pub(crate) async fn create_event(draft: &EventDraft) -> Result<i64, String> {
    call("create_event", DraftArgument { draft }).await
}

#[derive(Serialize)]
struct UpdateEventArguments<'a> {
    event: i64,
    occurrence: Option<OccurrenceRef>,
    draft: &'a EventDraft,
}

/// Changes the whole event (`occurrence` None) or one occurrence.
pub(crate) async fn update_event(
    event: i64,
    occurrence: Option<OccurrenceRef>,
    draft: &EventDraft,
) -> Result<(), String> {
    let arguments = UpdateEventArguments {
        event,
        occurrence,
        draft,
    };
    call("update_event", arguments).await
}

#[derive(Serialize)]
struct PlanArguments<'a> {
    event: Option<i64>,
    occurrence: Option<OccurrenceRef>,
    draft: Option<&'a EventDraft>,
}

/// The mail saving `draft` (or, without it, deleting the occurrence or the event) would send
/// to the attendees of the user's own event.
pub(crate) async fn invitation_plan(
    event: Option<i64>,
    occurrence: Option<OccurrenceRef>,
    draft: Option<&EventDraft>,
) -> Result<InvitationPlan, String> {
    let arguments = PlanArguments {
        event,
        occurrence,
        draft,
    };
    call("event_invitation_plan", arguments).await
}

/// Deletes the whole event (`occurrence` None) or one occurrence.
pub(crate) async fn delete_event(
    event: i64,
    occurrence: Option<OccurrenceRef>,
) -> Result<(), String> {
    call("delete_event", EventArguments { event, occurrence }).await
}

#[derive(Serialize)]
struct MoveEventArguments {
    event: i64,
    calendar: i64,
}

/// Moves the event (a repeating one as the whole series) into another calendar; returns its
/// new id.
pub(crate) async fn move_event(event: i64, calendar: i64) -> Result<i64, String> {
    call("move_event", MoveEventArguments { event, calendar }).await
}

#[derive(Serialize)]
struct RespondArguments {
    event: i64,
    occurrence: Option<OccurrenceRef>,
    response: InvitationResponse,
}

/// Answers the invitation for the series (`occurrence` None) or one occurrence.
pub(crate) async fn respond_to_event(
    event: i64,
    occurrence: Option<OccurrenceRef>,
    response: InvitationResponse,
) -> Result<(), String> {
    let arguments = RespondArguments {
        event,
        occurrence,
        response,
    };
    call("respond_to_event", arguments).await
}

pub(crate) async fn dav_conflicts() -> Result<Vec<DavConflict>, String> {
    call("dav_conflicts", ()).await
}

#[derive(Serialize)]
struct ResolveArguments {
    id: i64,
    choice: ConflictChoice,
}

pub(crate) async fn resolve_dav_conflict(id: i64, choice: ConflictChoice) -> Result<(), String> {
    call("resolve_dav_conflict", ResolveArguments { id, choice }).await
}
