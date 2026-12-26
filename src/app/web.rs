//! Links into the Google Cloud console.
use crate::bq::types::{JobId, TableRef};

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.:$*".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

const BASE: &str = "https://console.cloud.google.com/bigquery";

pub fn workspace(project: &str) -> String {
    format!("{BASE}?project={}", enc(project))
}

pub fn job(j: &JobId) -> String {
    format!("{BASE}?project={p}&j=bq:{}:{}&page=queryresults", enc(&j.location), enc(&j.id), p = enc(&j.project))
}

/// `billing` is the project the console opens in; `t.table` may be empty.
pub fn table(billing: &str, t: &TableRef) -> String {
    let at = format!("{BASE}?project={}&p={}&d={}", enc(billing), enc(&t.project), enc(&t.dataset));
    if t.table.is_empty() { format!("{at}&page=dataset") } else { format!("{at}&t={}&page=table", enc(&t.table)) }
}

pub fn open(url: &str) -> std::io::Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    let (cmd, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    use std::process::Stdio;
    std::process::Command::new(cmd).args(args).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        let j = JobId { project: "p".into(), id: "job_a-1".into(), location: "EU".into() };
        assert_eq!(job(&j), format!("{BASE}?project=p&j=bq:EU:job_a-1&page=queryresults"));
        assert_eq!(table("b", &TableRef::new("p", "d", "t x")), format!("{BASE}?project=b&p=p&d=d&t=t%20x&page=table"));
    }
}
