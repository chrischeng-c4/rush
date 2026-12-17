//! The helper commands of gws 0.22.5, as far as `--help` and argument errors
//! show them. Generated from its sources (Apache-2.0, Copyright 2026 Google
//! LLC): crates/google-workspace-cli/src/helpers/.
use super::cli::{Arg, ArgAction, Command};

/// Adds the helpers of the API named `name`, in the original's order.
pub(super) fn add(name: &str, cmd: Command) -> Command {
    match name {
        "drive" => drive(cmd),
        "sheets" => sheets(cmd),
        "gmail" => gmail(cmd),
        "calendar" => calendar(cmd),
        "docs" => docs(cmd),
        "chat" => chat(cmd),
        "script" => script(cmd),
        "workspaceevents" => workspaceevents(cmd),
        "modelarmor" => modelarmor(cmd),
        "workflow" => workflow(cmd),
        _ => cmd,
    }
}

fn drive(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
        Command::new("+upload")
            .about("[Helper] Upload a file with automatic metadata")
            .arg(
                Arg::new("file")
                    .help("Path to file to upload")
                    .required(true)
                    .index(1),
            )
            .arg(
                Arg::new("parent")
                    .long("parent")
                    .help("Parent folder ID")
                    .value_name("ID"),
            )
            .arg(
                Arg::new("name")
                    .long("name")
                    .help("Target filename (defaults to source filename)")
                    .value_name("NAME"),
            )
            .after_help(
                "\
EXAMPLES:
  gws drive +upload ./report.pdf
  gws drive +upload ./report.pdf --parent FOLDER_ID
  gws drive +upload ./data.csv --name 'Sales Data.csv'

TIPS:
  MIME type is detected automatically.
  Filename is inferred from the local path unless --name is given.",
            ),
    );
    cmd
}

fn sheets(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
        Command::new("+append")
            .about("[Helper] Append a row to a spreadsheet")
            .arg(
                Arg::new("spreadsheet")
                    .long("spreadsheet")
                    .help("Spreadsheet ID")
                    .required(true)
                    .value_name("ID"),
            )
            .arg(
                Arg::new("values")
                    .long("values")
                    .help("Comma-separated values (simple strings)")
                    .value_name("VALUES"),
            )
            .arg(
                Arg::new("json-values")
                    .long("json-values")
                    .help("JSON array of rows, e.g. '[[\"a\",\"b\"],[\"c\",\"d\"]]'")
                    .value_name("JSON"),
            )
            .after_help(
                r#"EXAMPLES:
  gws sheets +append --spreadsheet ID --values 'Alice,100,true'
  gws sheets +append --spreadsheet ID --json-values '[["a","b"],["c","d"]]'

TIPS:
  Use --values for simple single-row appends.
  Use --json-values for bulk multi-row inserts."#,
            ),
    );

    cmd = cmd.subcommand(
        Command::new("+read")
            .about("[Helper] Read values from a spreadsheet")
            .arg(
                Arg::new("spreadsheet")
                    .long("spreadsheet")
                    .help("Spreadsheet ID")
                    .required(true)
                    .value_name("ID"),
            )
            .arg(
                Arg::new("range")
                    .long("range")
                    .help("Range to read (e.g. 'Sheet1!A1:B2')")
                    .required(true)
                    .value_name("RANGE"),
            )
            .after_help(
                "\
EXAMPLES:
  gws sheets +read --spreadsheet ID --range \"Sheet1!A1:D10\"
  gws sheets +read --spreadsheet ID --range Sheet1

TIPS:
  Read-only — never modifies the spreadsheet.
  For advanced options, use the raw values.get API.",
            ),
    );

    cmd
}

fn gmail(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
        common_mail_args(
            Command::new("+send")
                .about("[Helper] Send an email")
                .arg(
                    Arg::new("to")
                        .long("to")
                        .help("Recipient email address(es), comma-separated")
                        .required(true)
                        .value_name("EMAILS"),
                )
                .arg(
                    Arg::new("subject")
                        .long("subject")
                        .help("Email subject")
                        .required(true)
                        .value_name("SUBJECT"),
                )
                .arg(
                    Arg::new("body")
                        .long("body")
                        .help("Email body (plain text, or HTML with --html)")
                        .required(true)
                        .value_name("TEXT"),
                )
                .arg(
                    Arg::new("from")
                        .long("from")
                        .help("Sender address (for send-as/alias; omit to use account default)")
                        .value_name("EMAIL"),
                ),
        )
        .after_help(
            "\
EXAMPLES:
  gws gmail +send --to alice@example.com --subject 'Hello' --body 'Hi Alice!'
  gws gmail +send --to alice@example.com --subject 'Hello' --body 'Hi!' --cc bob@example.com
  gws gmail +send --to alice@example.com --subject 'Hello' --body '<b>Bold</b> text' --html
  gws gmail +send --to alice@example.com --subject 'Hello' --body 'Hi!' --from alias@example.com
  gws gmail +send --to alice@example.com --subject 'Report' --body 'See attached' -a report.pdf
  gws gmail +send --to alice@example.com --subject 'Files' --body 'Two files' -a a.pdf -a b.csv
  gws gmail +send --to alice@example.com --subject 'Hello' --body 'Hi!' --draft

TIPS:
  Handles RFC 5322 formatting, MIME encoding, and base64 automatically.
  Use --from to send from a configured send-as alias instead of your primary address.
  Use -a/--attach to add file attachments. Can be specified multiple times. Total size limit: 25MB.
  With --html, use fragment tags (<p>, <b>, <a>, <br>, etc.) — no <html>/<body> wrapper needed.
  Use --draft to save the message as a draft instead of sending it immediately.",
        ),
    );

    cmd = cmd.subcommand(
        Command::new("+triage")
            .about("[Helper] Show unread inbox summary (sender, subject, date)")
            .arg(
                Arg::new("max")
                    .long("max")
                    .help("Maximum messages to show (default: 20)")
                    .default_value("20")
                    .value_name("N"),
            )
            .arg(
                Arg::new("query")
                    .long("query")
                    .help("Gmail search query (default: is:unread)")
                    .value_name("QUERY"),
            )
            .arg(
                Arg::new("labels")
                    .long("labels")
                    .help("Include label names in output")
                    .action(ArgAction::SetTrue),
            )
            .after_help(
                "\
EXAMPLES:
  gws gmail +triage
  gws gmail +triage --max 5 --query 'from:boss'
  gws gmail +triage --format json | jq '.[].subject'
  gws gmail +triage --labels

TIPS:
  Read-only — never modifies your mailbox.
  Defaults to table output format.",
            ),
    );

    cmd = cmd.subcommand(
            common_reply_args(
                Command::new("+reply")
                    .about("[Helper] Reply to a message (handles threading automatically)"),
            )
            .after_help(
                "\
EXAMPLES:
  gws gmail +reply --message-id 18f1a2b3c4d --body 'Thanks, got it!'
  gws gmail +reply --message-id 18f1a2b3c4d --body 'Looping in Carol' --cc carol@example.com
  gws gmail +reply --message-id 18f1a2b3c4d --body 'Adding Dave' --to dave@example.com
  gws gmail +reply --message-id 18f1a2b3c4d --body '<b>Bold reply</b>' --html
  gws gmail +reply --message-id 18f1a2b3c4d --body 'Updated version' -a updated.docx
  gws gmail +reply --message-id 18f1a2b3c4d --body 'Draft reply' --draft

TIPS:
  Automatically sets In-Reply-To, References, and threadId headers.
  Quotes the original message in the reply body.
  --to adds extra recipients to the To field.
  Use -a/--attach to add file attachments. Can be specified multiple times.
  With --html, the quoted block uses Gmail's gmail_quote CSS classes and preserves HTML formatting. \
Use fragment tags (<p>, <b>, <a>, etc.) — no <html>/<body> wrapper needed.
  With --html, inline images in the quoted message are preserved via cid: references.
  Use --draft to save the reply as a draft instead of sending it immediately.
  For reply-all, use +reply-all instead.",
            ),
        );

    cmd = cmd.subcommand(
            common_reply_args(
                Command::new("+reply-all")
                    .about("[Helper] Reply-all to a message (handles threading automatically)"),
            )
            .arg(
                Arg::new("remove")
                    .long("remove")
                    .help("Exclude recipients from the outgoing reply (comma-separated emails)")
                    .value_name("EMAILS"),
            )
            .after_help(
                    "\
EXAMPLES:
  gws gmail +reply-all --message-id 18f1a2b3c4d --body 'Sounds good to me!'
  gws gmail +reply-all --message-id 18f1a2b3c4d --body 'Updated' --remove bob@example.com
  gws gmail +reply-all --message-id 18f1a2b3c4d --body 'Adding Eve' --cc eve@example.com
  gws gmail +reply-all --message-id 18f1a2b3c4d --body '<i>Noted</i>' --html
  gws gmail +reply-all --message-id 18f1a2b3c4d --body 'Notes attached' -a notes.pdf
  gws gmail +reply-all --message-id 18f1a2b3c4d --body 'Draft reply' --draft

TIPS:
  Replies to the sender and all original To/CC recipients.
  Use --to to add extra recipients to the To field.
  Use --cc to add new CC recipients.
  Use --bcc for recipients who should not be visible to others.
  Use --remove to exclude recipients from the outgoing reply, including the sender or Reply-To target.
  The command fails if no To recipient remains after exclusions and --to additions.
  Use -a/--attach to add file attachments. Can be specified multiple times.
  With --html, the quoted block uses Gmail's gmail_quote CSS classes and preserves HTML formatting. \
Use fragment tags (<p>, <b>, <a>, etc.) — no <html>/<body> wrapper needed.
  With --html, inline images in the quoted message are preserved via cid: references.
  Use --draft to save the reply as a draft instead of sending it immediately.",
                ),
        );

    cmd = cmd.subcommand(
            common_mail_args(
                Command::new("+forward")
                    .about("[Helper] Forward a message to new recipients")
                    .arg(
                        Arg::new("message-id")
                            .long("message-id")
                            .help("Gmail message ID to forward")
                            .required(true)
                            .value_name("ID"),
                    )
                    .arg(
                        Arg::new("to")
                            .long("to")
                            .help("Recipient email address(es), comma-separated")
                            .required(true)
                            .value_name("EMAILS"),
                    )
                    .arg(
                        Arg::new("from")
                            .long("from")
                            .help("Sender address (for send-as/alias; omit to use account default)")
                            .value_name("EMAIL"),
                    )
                    .arg(
                        Arg::new("body")
                            .long("body")
                            .help("Optional note to include above the forwarded message (plain text, or HTML with --html)")
                            .value_name("TEXT"),
                    )
                    .arg(
                        Arg::new("no-original-attachments")
                            .long("no-original-attachments")
                            .help("Do not include file attachments from the original message (inline images in --html mode are preserved)")
                            .action(ArgAction::SetTrue),
                    ),
            )
            .after_help(
                    "\
EXAMPLES:
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com --body 'FYI see below'
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com --cc eve@example.com
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com --body '<p>FYI</p>' --html
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com -a notes.pdf
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com --no-original-attachments
  gws gmail +forward --message-id 18f1a2b3c4d --to dave@example.com --draft

TIPS:
  Includes the original message with sender, date, subject, and recipients.
  Original attachments are included by default (matching Gmail web behavior).
  With --html, inline images are also preserved via cid: references.
  In plain-text mode, inline images are not included (matching Gmail web).
  Use --no-original-attachments to forward without the original message's files.
  Use -a/--attach to add extra file attachments. Can be specified multiple times.
  Combined size of original and user attachments is limited to 25MB.
  With --html, the forwarded block uses Gmail's gmail_quote CSS classes and preserves HTML formatting. \
Use fragment tags (<p>, <b>, <a>, etc.) — no <html>/<body> wrapper needed.
  Use --draft to save the forward as a draft instead of sending it immediately.",
                ),
        );

    cmd = cmd.subcommand(
        Command::new("+read")
            .about("[Helper] Read a message and extract its body or headers")
            .arg(
                Arg::new("id")
                    .long("id")
                    .alias("message-id")
                    .required(true)
                    .help("The Gmail message ID to read")
                    .value_name("ID"),
            )
            .arg(
                Arg::new("headers")
                    .long("headers")
                    .help("Include headers (From, To, Subject, Date) in the output")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("format")
                    .long("format")
                    .help("Output format (text, json)")
                    .value_parser(["text", "json"])
                    .default_value("text"),
            )
            .arg(
                Arg::new("html")
                    .long("html")
                    .help("Return HTML body instead of plain text")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("dry-run")
                    .long("dry-run")
                    .help("Show the request that would be sent without executing it")
                    .action(ArgAction::SetTrue),
            )
            .after_help(
                "\
EXAMPLES:
  gws gmail +read --id 18f1a2b3c4d
  gws gmail +read --id 18f1a2b3c4d --headers
  gws gmail +read --id 18f1a2b3c4d --format json | jq '.body'

TIPS:
  Converts HTML-only messages to plain text automatically.
  Handles multipart/alternative and base64 decoding.",
            ),
    );

    cmd = cmd.subcommand(
        Command::new("+watch")
            .about("[Helper] Watch for new emails and stream them as NDJSON")
            .arg(
                Arg::new("project")
                    .long("project")
                    .help("GCP project ID for Pub/Sub resources")
                    .value_name("PROJECT"),
            )
            .arg(
                Arg::new("subscription")
                    .long("subscription")
                    .help("Existing Pub/Sub subscription name (skip setup)")
                    .value_name("NAME"),
            )
            .arg(
                Arg::new("topic")
                    .long("topic")
                    .help("Existing Pub/Sub topic with Gmail push permission already granted")
                    .value_name("TOPIC"),
            )
            .arg(
                Arg::new("label-ids")
                    .long("label-ids")
                    .help("Comma-separated Gmail label IDs to filter (e.g., INBOX,UNREAD)")
                    .value_name("LABELS"),
            )
            .arg(
                Arg::new("max-messages")
                    .long("max-messages")
                    .help("Max messages per pull batch")
                    .value_name("N")
                    .default_value("10"),
            )
            .arg(
                Arg::new("poll-interval")
                    .long("poll-interval")
                    .help("Seconds between pulls")
                    .value_name("SECS")
                    .default_value("5"),
            )
            .arg(
                Arg::new("msg-format")
                    .long("msg-format")
                    .help("Gmail message format: full, metadata, minimal, raw")
                    .value_name("FORMAT")
                    .value_parser(["full", "metadata", "minimal", "raw"])
                    .default_value("full"),
            )
            .arg(
                Arg::new("once")
                    .long("once")
                    .help("Pull once and exit")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("cleanup")
                    .long("cleanup")
                    .help("Delete created Pub/Sub resources on exit")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("output-dir")
                    .long("output-dir")
                    .help("Write each message to a separate JSON file in this directory")
                    .value_name("DIR"),
            )
            .after_help(
                "\
EXAMPLES:
  gws gmail +watch --project my-gcp-project
  gws gmail +watch --project my-project --label-ids INBOX --once
  gws gmail +watch --subscription projects/p/subscriptions/my-sub
  gws gmail +watch --project my-project --cleanup --output-dir ./emails

TIPS:
  Gmail watch expires after 7 days — re-run to renew.
  Without --cleanup, Pub/Sub resources persist for reconnection.
  Press Ctrl-C to stop gracefully.",
            ),
    );

    cmd
}

fn common_mail_args(cmd: Command) -> Command {
    cmd.arg(
        Arg::new("attach")
            .short('a')
            .long("attach")
            .help("Attach a file (can be specified multiple times)")
            .action(ArgAction::Append)
            .value_name("PATH"),
    )
    .arg(
        Arg::new("cc")
            .long("cc")
            .help("CC email address(es), comma-separated")
            .value_name("EMAILS"),
    )
    .arg(
        Arg::new("bcc")
            .long("bcc")
            .help("BCC email address(es), comma-separated")
            .value_name("EMAILS"),
    )
    .arg(
        Arg::new("html")
            .long("html")
            .help("Treat --body as HTML content (default is plain text)")
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new("dry-run")
            .long("dry-run")
            .help("Show the request that would be sent without executing it")
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new("draft")
            .long("draft")
            .help("Save as draft instead of sending")
            .action(ArgAction::SetTrue),
    )
}

fn common_reply_args(cmd: Command) -> Command {
    common_mail_args(
        cmd.arg(
            Arg::new("message-id")
                .long("message-id")
                .help("Gmail message ID to reply to")
                .required(true)
                .value_name("ID"),
        )
        .arg(
            Arg::new("body")
                .long("body")
                .help("Reply body (plain text, or HTML with --html)")
                .required(true)
                .value_name("TEXT"),
        )
        .arg(
            Arg::new("from")
                .long("from")
                .help("Sender address (for send-as/alias; omit to use account default)")
                .value_name("EMAIL"),
        )
        .arg(
            Arg::new("to")
                .long("to")
                .help("Additional To email address(es), comma-separated")
                .value_name("EMAILS"),
        ),
    )
}

fn calendar(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
            Command::new("+insert")
                .about("[Helper] create a new event")
                .arg(
                    Arg::new("calendar")
                        .long("calendar")
                        .help("Calendar ID (default: primary)")
                        .default_value("primary")
                        .value_name("ID"),
                )
                .arg(
                    Arg::new("summary")
                        .long("summary")
                        .help("Event summary/title")
                        .required(true)
                        .value_name("TEXT"),
                )
                .arg(
                    Arg::new("start")
                        .long("start")
                        .help("Start time (ISO 8601, e.g., 2024-01-01T10:00:00Z)")
                        .required(true)
                        .value_name("TIME"),
                )
                .arg(
                    Arg::new("end")
                        .long("end")
                        .help("End time (ISO 8601)")
                        .required(true)
                        .value_name("TIME"),
                )
                .arg(
                    Arg::new("location")
                        .long("location")
                        .help("Event location")
                        .value_name("TEXT"),
                )
                .arg(
                    Arg::new("description")
                        .long("description")
                        .help("Event description/body")
                        .value_name("TEXT"),
                )
                .arg(
                    Arg::new("attendee")
                        .long("attendee")
                        .help("Attendee email (can be used multiple times)")
                        .value_name("EMAIL")
                        .action(ArgAction::Append),
                )
                .arg(
                    Arg::new("meet")
                        .long("meet")
                        .help("Add a Google Meet video conference link")
                        .action(ArgAction::SetTrue),
                )
                .after_help("\
EXAMPLES:
  gws calendar +insert --summary 'Standup' --start '2026-06-17T09:00:00-07:00' --end '2026-06-17T09:30:00-07:00'
  gws calendar +insert --summary 'Review' --start ... --end ... --attendee alice@example.com
  gws calendar +insert --summary 'Meet' --start ... --end ... --meet

TIPS:
  Use RFC3339 format for times (e.g. 2026-06-17T09:00:00-07:00).
  The --meet flag automatically adds a Google Meet link to the event."),
        );
    cmd = cmd.subcommand(
            Command::new("+agenda")
                .about("[Helper] Show upcoming events across all calendars")
                .arg(
                    Arg::new("today")
                        .long("today")
                        .help("Show today's events")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("tomorrow")
                        .long("tomorrow")
                        .help("Show tomorrow's events")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("week")
                        .long("week")
                        .help("Show this week's events")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("days")
                        .long("days")
                        .help("Number of days ahead to show")
                        .value_name("N"),
                )
                .arg(
                    Arg::new("calendar")
                        .long("calendar")
                        .help("Filter to specific calendar name or ID")
                        .value_name("NAME"),
                )
                .arg(
                    Arg::new("timezone")
                        .long("timezone")
                        .alias("tz")
                        .help("IANA timezone override (e.g. America/Denver). Defaults to Google account timezone.")
                        .value_name("TZ"),
                )
                .after_help(
                    "\
EXAMPLES:
  gws calendar +agenda
  gws calendar +agenda --today
  gws calendar +agenda --week --format table
  gws calendar +agenda --days 3 --calendar 'Work'
  gws calendar +agenda --today --timezone America/New_York

TIPS:
  Read-only — never modifies events.
  Queries all calendars by default; use --calendar to filter.
  Uses your Google account timezone by default; override with --timezone.",
                ),
        );
    cmd
}

fn docs(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
        Command::new("+write")
            .about("[Helper] Append text to a document")
            .arg(
                Arg::new("document")
                    .long("document")
                    .help("Document ID")
                    .required(true)
                    .value_name("ID"),
            )
            .arg(
                Arg::new("text")
                    .long("text")
                    .help("Text to append (plain text)")
                    .required(true)
                    .value_name("TEXT"),
            )
            .after_help(
                "\
EXAMPLES:
  gws docs +write --document DOC_ID --text 'Hello, world!'

TIPS:
  Text is inserted at the end of the document body.
  For rich formatting, use the raw batchUpdate API instead.",
            ),
    );
    cmd
}

fn chat(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
        Command::new("+send")
            .about("[Helper] Send a message to a space")
            .arg(
                Arg::new("space")
                    .long("space")
                    .help("Space name (e.g. spaces/AAAA...)")
                    .required(true)
                    .value_name("NAME"),
            )
            .arg(
                Arg::new("text")
                    .long("text")
                    .help("Message text (plain text)")
                    .required(true)
                    .value_name("TEXT"),
            )
            .after_help(
                "\
EXAMPLES:
  gws chat +send --space spaces/AAAAxxxx --text 'Hello team!'

TIPS:
  Use 'gws chat spaces list' to find space names.
  For cards or threaded replies, use the raw API instead.",
            ),
    );
    cmd
}

fn script(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
        Command::new("+push")
            .about("[Helper] Upload local files to an Apps Script project")
            .arg(
                Arg::new("script")
                    .long("script")
                    .help("Script Project ID")
                    .required(true)
                    .value_name("ID"),
            )
            .arg(
                Arg::new("dir")
                    .long("dir")
                    .help("Directory containing script files (defaults to current dir)")
                    .value_name("DIR"),
            )
            .after_help(
                "\
EXAMPLES:
  gws script +push --script SCRIPT_ID
  gws script +push --script SCRIPT_ID --dir ./src

TIPS:
  Supports .gs, .js, .html, and appsscript.json files.
  Skips hidden files and node_modules automatically.
  This replaces ALL files in the project.",
            ),
    );
    cmd
}

fn workspaceevents(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
            Command::new("+subscribe")
                .about("[Helper] Subscribe to Workspace events and stream them as NDJSON")
                .arg(
                    Arg::new("target")
                        .long("target")
                        .help(
                            "Workspace resource URI (e.g., //chat.googleapis.com/spaces/SPACE_ID)",
                        )
                        .value_name("URI"),
                )
                .arg(
                    Arg::new("event-types")
                        .long("event-types")
                        .help("Comma-separated CloudEvents types to subscribe to")
                        .value_name("TYPES"),
                )
                .arg(
                    Arg::new("project")
                        .long("project")
                        .help("GCP project ID for Pub/Sub resources")
                        .value_name("PROJECT"),
                )
                .arg(
                    Arg::new("subscription")
                        .long("subscription")
                        .help("Existing Pub/Sub subscription name (skip setup)")
                        .value_name("NAME"),
                )
                .arg(
                    Arg::new("max-messages")
                        .long("max-messages")
                        .help("Max messages per pull batch (default: 10)")
                        .value_name("N")
                        .default_value("10"),
                )
                .arg(
                    Arg::new("poll-interval")
                        .long("poll-interval")
                        .help("Seconds between pulls (default: 5)")
                        .value_name("SECS")
                        .default_value("5"),
                )
                .arg(
                    Arg::new("once")
                        .long("once")
                        .help("Pull once and exit")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("cleanup")
                        .long("cleanup")
                        .help("Delete created Pub/Sub resources on exit")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("no-ack")
                        .long("no-ack")
                        .help("Don't auto-acknowledge messages")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("output-dir")
                        .long("output-dir")
                        .help("Write each event to a separate JSON file in this directory")
                        .value_name("DIR"),
                )
                .after_help("\
EXAMPLES:
  gws events +subscribe --target '//chat.googleapis.com/spaces/SPACE' --event-types 'google.workspace.chat.message.v1.created' --project my-project
  gws events +subscribe --subscription projects/p/subscriptions/my-sub --once
  gws events +subscribe ... --cleanup --output-dir ./events

TIPS:
  Without --cleanup, Pub/Sub resources persist for reconnection.
  Press Ctrl-C to stop gracefully."),
        );

    cmd = cmd.subcommand(
        Command::new("+renew")
            .about("[Helper] Renew/reactivate Workspace Events subscriptions")
            .arg(
                Arg::new("name")
                    .long("name")
                    .help("Subscription name to reactivate (e.g., subscriptions/SUB_ID)")
                    .value_name("NAME"),
            )
            .arg(
                Arg::new("all")
                    .long("all")
                    .help("Renew all subscriptions expiring within --within window")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new("within")
                    .long("within")
                    .help("Time window for --all (e.g., 1h, 30m, 2d)")
                    .value_name("DURATION")
                    .default_value("1h"),
            )
            .after_help(
                "\
EXAMPLES:
  gws events +renew --name subscriptions/SUB_ID
  gws events +renew --all --within 2d

TIPS:
  Subscriptions expire if not renewed periodically.
  Use --all with a cron job to keep subscriptions alive.",
            ),
    );

    cmd
}

fn modelarmor(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(
            Command::new("+sanitize-prompt")
                .about("[Helper] Sanitize a user prompt through a Model Armor template")
                .arg(
                    Arg::new("template")
                        .long("template")
                        .help("Full template resource name (projects/PROJECT/locations/LOCATION/templates/TEMPLATE)")
                        .required(true)
                        .value_name("NAME"),
                )
                .arg(
                    Arg::new("text")
                        .long("text")
                        .help("Text content to sanitize")
                        .value_name("TEXT"),
                )
                .arg(
                    Arg::new("json")
                        .long("json")
                        .help("Full JSON request body (overrides --text)")
                        .value_name("JSON"),
                )
                .after_help("\
EXAMPLES:
  gws modelarmor +sanitize-prompt --template projects/P/locations/L/templates/T --text 'user input'
  echo 'prompt' | gws modelarmor +sanitize-prompt --template ...

TIPS:
  If neither --text nor --json is given, reads from stdin.
  For outbound safety, use +sanitize-response instead."),
        );

    cmd = cmd.subcommand(
            Command::new("+sanitize-response")
                .about("[Helper] Sanitize a model response through a Model Armor template")
                .arg(
                    Arg::new("template")
                        .long("template")
                        .help("Full template resource name (projects/PROJECT/locations/LOCATION/templates/TEMPLATE)")
                        .required(true)
                        .value_name("NAME"),
                )
                .arg(
                    Arg::new("text")
                        .long("text")
                        .help("Text content to sanitize")
                        .value_name("TEXT"),
                )
                .arg(
                    Arg::new("json")
                        .long("json")
                        .help("Full JSON request body (overrides --text)")
                        .value_name("JSON"),
                )
                .after_help("\
EXAMPLES:
  gws modelarmor +sanitize-response --template projects/P/locations/L/templates/T --text 'model output'
  model_cmd | gws modelarmor +sanitize-response --template ...

TIPS:
  Use for outbound safety (model -> user).
  For inbound safety (user -> model), use +sanitize-prompt."),
        );

    cmd = cmd.subcommand(
            Command::new("+create-template")
                .about("[Helper] Create a new Model Armor template")
                .arg(
                    Arg::new("project")
                        .long("project")
                        .help("GCP project ID")
                        .required(true)
                        .value_name("PROJECT"),
                )
                .arg(
                    Arg::new("location")
                        .long("location")
                        .help("GCP location (e.g. us-central1)")
                        .required(true)
                        .value_name("LOCATION"),
                )
                .arg(
                    Arg::new("template-id")
                        .long("template-id")
                        .help("Template ID to create")
                        .required(true)
                        .value_name("ID"),
                )
                .arg(
                    Arg::new("preset")
                        .long("preset")
                        .help("Use a preset template: jailbreak")
                        .value_name("PRESET")
                        .value_parser(["jailbreak"]),
                )
                .arg(
                    Arg::new("json")
                        .long("json")
                        .help("JSON body for the template configuration (overrides --preset)")
                        .value_name("JSON"),
                )
                .after_help("\
EXAMPLES:
  gws modelarmor +create-template --project P --location us-central1 --template-id my-tmpl --preset jailbreak
  gws modelarmor +create-template --project P --location us-central1 --template-id my-tmpl --json '{...}'

TIPS:
  Defaults to the jailbreak preset if neither --preset nor --json is given.
  Use the resulting template name with +sanitize-prompt and +sanitize-response."),
        );

    cmd
}

fn workflow(mut cmd: Command) -> Command {
    cmd = cmd.subcommand(build_standup_report_cmd());
    cmd = cmd.subcommand(build_meeting_prep_cmd());
    cmd = cmd.subcommand(build_email_to_task_cmd());
    cmd = cmd.subcommand(build_weekly_digest_cmd());
    cmd = cmd.subcommand(build_file_announce_cmd());
    cmd
}

fn build_standup_report_cmd() -> Command {
    Command::new("+standup-report")
        .about("[Helper] Today's meetings + open tasks as a standup summary")
        .arg(
            Arg::new("format")
                .long("format")
                .help("Output format: json (default), table, yaml, csv")
                .value_name("FORMAT")
                .global(true),
        )
        .after_help(
            "\
EXAMPLES:
  gws workflow +standup-report
  gws workflow +standup-report --format table

TIPS:
  Read-only — never modifies data.
  Combines calendar agenda (today) with tasks list.",
        )
}

fn build_meeting_prep_cmd() -> Command {
    Command::new("+meeting-prep")
        .about("[Helper] Prepare for your next meeting: agenda, attendees, and linked docs")
        .arg(
            Arg::new("calendar")
                .long("calendar")
                .help("Calendar ID (default: primary)")
                .default_value("primary")
                .value_name("ID"),
        )
        .arg(
            Arg::new("format")
                .long("format")
                .help("Output format: json (default), table, yaml, csv")
                .value_name("FORMAT")
                .global(true),
        )
        .after_help(
            "\
EXAMPLES:
  gws workflow +meeting-prep
  gws workflow +meeting-prep --calendar Work

TIPS:
  Read-only — never modifies data.
  Shows the next upcoming event with attendees and description.",
        )
}

fn build_email_to_task_cmd() -> Command {
    Command::new("+email-to-task")
        .about("[Helper] Convert a Gmail message into a Google Tasks entry")
        .arg(
            Arg::new("message-id")
                .long("message-id")
                .help("Gmail message ID to convert")
                .required(true)
                .value_name("ID"),
        )
        .arg(
            Arg::new("tasklist")
                .long("tasklist")
                .help("Task list ID (default: @default)")
                .default_value("@default")
                .value_name("ID"),
        )
        .after_help(
            "\
EXAMPLES:
  gws workflow +email-to-task --message-id MSG_ID
  gws workflow +email-to-task --message-id MSG_ID --tasklist LIST_ID

TIPS:
  Reads the email subject as the task title and snippet as notes.
  Creates a new task — confirm with the user before executing.",
        )
}

fn build_weekly_digest_cmd() -> Command {
    Command::new("+weekly-digest")
        .about("[Helper] Weekly summary: this week's meetings + unread email count")
        .arg(
            Arg::new("format")
                .long("format")
                .help("Output format: json (default), table, yaml, csv")
                .value_name("FORMAT")
                .global(true),
        )
        .after_help(
            "\
EXAMPLES:
  gws workflow +weekly-digest
  gws workflow +weekly-digest --format table

TIPS:
  Read-only — never modifies data.
  Combines calendar agenda (week) with gmail triage summary.",
        )
}

fn build_file_announce_cmd() -> Command {
    Command::new("+file-announce")
        .about("[Helper] Announce a Drive file in a Chat space")
        .arg(
            Arg::new("file-id")
                .long("file-id")
                .help("Drive file ID to announce")
                .required(true)
                .value_name("ID"),
        )
        .arg(
            Arg::new("space")
                .long("space")
                .help("Chat space name (e.g. spaces/SPACE_ID)")
                .required(true)
                .value_name("SPACE"),
        )
        .arg(
            Arg::new("message")
                .long("message")
                .help("Custom announcement message")
                .value_name("TEXT"),
        )
        .arg(
            Arg::new("format")
                .long("format")
                .help("Output format: json (default), table, yaml, csv")
                .value_name("FORMAT")
                .global(true),
        )
        .after_help(
            "\
EXAMPLES:
  gws workflow +file-announce --file-id FILE_ID --space spaces/ABC123
  gws workflow +file-announce --file-id FILE_ID --space spaces/ABC123 --message 'Check this out!'

TIPS:
  This is a write command — sends a Chat message.
  Use `gws drive +upload` first to upload the file, then announce it here.
  Fetches the file name from Drive to build the announcement.",
        )
}
