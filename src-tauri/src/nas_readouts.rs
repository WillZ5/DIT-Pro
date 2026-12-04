use std::io;
use std::path::Path;

use anyhow::{bail, Context, Result};
use app_lib::{report, rushes_log};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

pub fn run(database: &Path) -> Result<Value> {
    let request: Value = serde_json::from_reader(io::stdin().lock())?;
    let field = |key: &str| {
        request[key]
            .as_str()
            .with_context(|| format!("Missing {key}"))
    };
    let locale = rushes_log::ReportLocale::from_code(request["locale"].as_str());
    match field("action")? {
        "jobs" => {
            let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let ids = request["ids"].as_array().context("Missing job IDs")?;
            let reports = ids
                .iter()
                .map(|id| report::get_job_report(&conn, id.as_str().context("Invalid job ID")?))
                .collect::<Result<Vec<_>>>()?;
            Ok(serde_json::to_value(reports)?)
        }
        "rushes" => {
            let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            Ok(serde_json::to_value(rushes_log::get_rushes_log(
                &conn,
                field("date")?,
            )?)?)
        }
        "render-day" => {
            let data = serde_json::from_value(request["report"].clone())?;
            Ok(json!(match field("format")? {
                "html" => report::render_day_report_html(&data),
                "txt" => report::render_day_report_txt(&data),
                _ => bail!("Unsupported report format"),
            }))
        }
        "render-job" => {
            let data = serde_json::from_value(request["report"].clone())?;
            Ok(json!(match field("format")? {
                "html" => report::render_job_report_html(&data),
                "txt" => report::render_job_report_txt(&data),
                _ => bail!("Unsupported report format"),
            }))
        }
        "render-rushes" => {
            let data = serde_json::from_value(request["report"].clone())?;
            let content = match field("format")? {
                "csv" => rushes_log::export_to_string_localized(
                    &data,
                    &rushes_log::ExportFormat::Csv,
                    locale,
                ),
                "tsv" => rushes_log::export_to_string_localized(
                    &data,
                    &rushes_log::ExportFormat::Tsv,
                    locale,
                ),
                "xlsx" => rushes_log::excel::export_xlsx_localized(
                    &data,
                    Path::new(field("output")?),
                    locale,
                )?,
                "pdf" => rushes_log::pdf::export_pdf_localized(
                    &data,
                    Path::new(field("output")?),
                    locale,
                )?,
                _ => bail!("Unsupported rushes log format"),
            };
            Ok(json!(content))
        }
        _ => bail!("Unsupported NAS report operation"),
    }
}
