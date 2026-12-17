//! GET method allowlist, checked against the installed Discovery cache.
//! Each query stays on the listed origin. For reserved templates, shape
//! describes the permitted resource segments. A star is a single identifier.
//! See tests/fixtures/google/workspace for the revision and reference cases.
use super::Method;

const fn method(
    id: &'static str,
    version: &'static str,
    origin: &'static str,
    path: &'static str,
    shape: &'static str,
) -> Method {
    Method {
        id,
        version,
        origin,
        path,
        shape,
    }
}

#[rustfmt::skip]
pub(super) const METHODS: &[Method] = &[
    method("drive.files.list", "v3", "https://www.googleapis.com", "drive/v3/files", ""),
    method("drive.files.get", "v3", "https://www.googleapis.com", "drive/v3/files/{fileId}", ""),
    method("sheets.spreadsheets.get", "v4", "https://sheets.googleapis.com", "v4/spreadsheets/{spreadsheetId}", ""),
    method("sheets.spreadsheets.values.get", "v4", "https://sheets.googleapis.com", "v4/spreadsheets/{spreadsheetId}/values/{range}", ""),
    method("gmail.users.messages.list", "v1", "https://gmail.googleapis.com", "gmail/v1/users/{userId}/messages", ""),
    method("gmail.users.messages.get", "v1", "https://gmail.googleapis.com", "gmail/v1/users/{userId}/messages/{id}", ""),
    method("calendar.events.list", "v3", "https://www.googleapis.com", "calendar/v3/calendars/{calendarId}/events", ""),
    method("docs.documents.get", "v1", "https://docs.googleapis.com", "v1/documents/{documentId}", ""),
    method("slides.presentations.get", "v1", "https://slides.googleapis.com", "v1/presentations/{+presentationId}", "*"),
    method("slides.presentations.pages.get", "v1", "https://slides.googleapis.com", "v1/presentations/{presentationId}/pages/{pageObjectId}", ""),
    method("tasks.tasks.list", "v1", "https://tasks.googleapis.com", "tasks/v1/lists/{tasklist}/tasks", ""),
    method("tasks.tasks.get", "v1", "https://tasks.googleapis.com", "tasks/v1/lists/{tasklist}/tasks/{task}", ""),
    method("tasks.tasklists.list", "v1", "https://tasks.googleapis.com", "tasks/v1/users/@me/lists", ""),
    method("tasks.tasklists.get", "v1", "https://tasks.googleapis.com", "tasks/v1/users/@me/lists/{tasklist}", ""),
    method("people.people.get", "v1", "https://people.googleapis.com", "v1/{+resourceName}", "people/*"),
    method("people.people.connections.list", "v1", "https://people.googleapis.com", "v1/{+resourceName}/connections", "people/*"),
    method("chat.spaces.list", "v1", "https://chat.googleapis.com", "v1/spaces", ""),
    method("chat.spaces.get", "v1", "https://chat.googleapis.com", "v1/{+name}", "spaces/*"),
    method("chat.spaces.messages.list", "v1", "https://chat.googleapis.com", "v1/{+parent}/messages", "spaces/*"),
    method("chat.spaces.messages.get", "v1", "https://chat.googleapis.com", "v1/{+name}", "spaces/*/messages/*"),
    method("drive.permissions.list", "v3", "https://www.googleapis.com", "drive/v3/files/{fileId}/permissions", ""),
    method("drive.permissions.get", "v3", "https://www.googleapis.com", "drive/v3/files/{fileId}/permissions/{permissionId}", ""),
    method("forms.forms.get", "v1", "https://forms.googleapis.com", "v1/forms/{formId}", ""),
    method("forms.forms.responses.list", "v1", "https://forms.googleapis.com", "v1/forms/{formId}/responses", ""),
    method("forms.forms.responses.get", "v1", "https://forms.googleapis.com", "v1/forms/{formId}/responses/{responseId}", ""),
    method("meet.conferenceRecords.list", "v2", "https://meet.googleapis.com", "v2/conferenceRecords", ""),
    method("meet.conferenceRecords.get", "v2", "https://meet.googleapis.com", "v2/{+name}", "conferenceRecords/*"),
    method("meet.spaces.get", "v2", "https://meet.googleapis.com", "v2/{+name}", "spaces/*"),
    method("keep.notes.list", "v1", "https://keep.googleapis.com", "v1/notes", ""),
    method("keep.notes.get", "v1", "https://keep.googleapis.com", "v1/{+name}", "notes/*"),
    method("classroom.courses.list", "v1", "https://classroom.googleapis.com", "v1/courses", ""),
    method("classroom.courses.get", "v1", "https://classroom.googleapis.com", "v1/courses/{id}", ""),
    method("reports.activities.list", "reports_v1", "https://admin.googleapis.com", "admin/reports/v1/activity/users/{userKey}/applications/{applicationName}", ""),
    method("reports.customerUsageReports.get", "reports_v1", "https://admin.googleapis.com", "admin/reports/v1/usage/dates/{date}", ""),
    method("script.projects.get", "v1", "https://script.googleapis.com", "v1/projects/{scriptId}", ""),
    method("script.projects.getContent", "v1", "https://script.googleapis.com", "v1/projects/{scriptId}/content", ""),
    method("script.projects.versions.list", "v1", "https://script.googleapis.com", "v1/projects/{scriptId}/versions", ""),
    method("workspaceevents.subscriptions.list", "v1", "https://workspaceevents.googleapis.com", "v1/subscriptions", ""),
    method("workspaceevents.subscriptions.get", "v1", "https://workspaceevents.googleapis.com", "v1/{+name}", "subscriptions/*"),
];
