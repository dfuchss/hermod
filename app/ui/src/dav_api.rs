//! Typed wrappers of the contacts and event editing commands.

use hermod_protocol::{
    AddressBookSummary, ConflictChoice, ContactCard, ContactDetails, ContactListEntry,
    DavAccountSummary, DavConflict, EventDetails, EventDraft, InvitationPlan, InvitationResponse,
    OccurrenceRef,
};

crate::tauri::commands! {
    pub(crate) fn list_dav_accounts() -> Vec<DavAccountSummary>;

    fn contacts(query: Option<&str>) -> Vec<ContactListEntry> = "list_contacts";

    /// Uses the address the account's discovery was redirected to, `target`, as its URL: the
    /// backend refuses it if the redirect is another one by now, asks the user in a window of its
    /// own, and wants the password typed again for a new server.
    pub(crate) fn confirm_dav_redirect(account: &str, target: &str, password: &str) -> ();

    /// The Local address book (on this device only).
    pub(crate) fn local_address_book() -> AddressBookSummary;

    /// The contact that has `address` among its addresses, if any.
    pub(crate) fn contact_by_address(address: &str) -> Option<i64>;

    pub(crate) fn contact_details(id: i64) -> ContactDetails;

    /// The photo of a contact (a `data:` URL), if it has one.
    pub(crate) fn contact_photo(id: i64) -> Option<String>;

    pub(crate) fn create_contact(address_book: i64, card: &ContactCard) -> i64;

    pub(crate) fn update_contact(id: i64, card: &ContactCard) -> ();

    pub(crate) fn delete_contact(id: i64) -> ();

    /// Moves the contact into another address book; returns its new id.
    pub(crate) fn move_contact(id: i64, address_book: i64) -> i64;

    pub(crate) fn event_details(event: i64, occurrence: Option<OccurrenceRef>) -> EventDetails;

    pub(crate) fn create_event(draft: &EventDraft) -> i64;

    /// Changes the whole event (`occurrence` None) or one occurrence.
    pub(crate) fn update_event(
        event: i64,
        occurrence: Option<OccurrenceRef>,
        draft: &EventDraft,
    ) -> ();

    /// The mail saving `draft` (or, without it, deleting the occurrence or the event) would send
    /// to the attendees of the user's own event.
    pub(crate) fn invitation_plan(
        event: Option<i64>,
        occurrence: Option<OccurrenceRef>,
        draft: Option<&EventDraft>,
    ) -> InvitationPlan = "event_invitation_plan";

    /// Deletes the whole event (`occurrence` None) or one occurrence.
    pub(crate) fn delete_event(event: i64, occurrence: Option<OccurrenceRef>) -> ();

    /// Moves the event (a repeating one as the whole series) into another calendar; returns its
    /// new id.
    pub(crate) fn move_event(event: i64, calendar: i64) -> i64;

    /// Answers the invitation for the series (`occurrence` None) or one occurrence.
    pub(crate) fn respond_to_event(
        event: i64,
        occurrence: Option<OccurrenceRef>,
        response: InvitationResponse,
    ) -> ();

    pub(crate) fn dav_conflicts() -> Vec<DavConflict>;

    pub(crate) fn resolve_dav_conflict(id: i64, choice: ConflictChoice) -> ();
}

/// Every contact, or those matching `query` (name or address words starting with its words).
pub(crate) async fn list_contacts(query: &str) -> Result<Vec<ContactListEntry>, String> {
    contacts(Some(query.trim()).filter(|query| !query.is_empty())).await
}
