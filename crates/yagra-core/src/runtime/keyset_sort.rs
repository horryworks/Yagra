// SPDX-License-Identifier: AGPL-3.0-only
//! A keyset-paged list read in an order the caller chose (ADR-228 Inc.5).
//!
//! Alert history, the notification delivery log and the saved findings are append-only tables read
//! newest first. This is the one place that writes the other orders, so the three cannot disagree
//! about the rules:
//!
//! - **Rows with the same value stay newest first**, whichever way the column runs. That is what
//!   makes the order total, so a page boundary inside a tie neither repeats nor skips a row.
//! - **A row with no value comes last in both directions**, the rule `web/src/lib/tableSort.ts`
//!   keeps for a list sorted in the browser.
//! - **The cursor is a row's id.** The statement reads that row's own value again rather than
//!   taking it from the client, so the client pages with the `before`/`before_id` it already has.
//!
//! Every fragment here is this crate's own text. A request chooses among an enum's variants and
//! never contributes a character to the statement.

use sqlx::PgPool;

/// Which way the chosen column runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

yagra_base::stored_enum::token_enum!(SortDir, [Asc => "asc", Desc => "desc"]);

/// The order of one page. `K` is the list's own set of sortable columns, time excepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageOrder<K> {
    /// The list's own order, and what a request that names no column gets.
    #[default]
    Newest,
    Oldest,
    By(K, SortDir),
}

impl<K> PageOrder<K> {
    /// Whether the list's own statement, with its `(time, id)` cursor, answers this.
    pub const fn is_newest(&self) -> bool {
        matches!(self, Self::Newest)
    }
}

/// The row a page was to continue from is no longer in the table, so where it stood in the chosen
/// order cannot be read. Said rather than answered with an empty page, which means "the end".
#[derive(Debug, thiserror::Error)]
#[error("the row the cursor names no longer exists")]
pub struct CursorGone;

/// The parts of a list's statement. `filters` may use `$1..` up to `limit - 1`; `$limit` is the
/// page size and `$limit + 1` the id of the last row already held, or `NULL` for the first page.
pub(crate) struct PageParts<'a> {
    pub columns: &'a str,
    pub from: &'a str,
    pub filters: &'a str,
    pub at: &'a str,
    pub id: &'a str,
    pub id_type: &'a str,
    pub limit: usize,
}

impl PageParts<'_> {
    /// The page in `key` order.
    pub fn by(&self, key: &str, dir: SortDir) -> String {
        let (beyond, order) = match dir {
            SortDir::Asc => (">", "ASC"),
            SortDir::Desc => ("<", "DESC"),
        };
        let (at, id) = (self.at, self.id);
        self.page(
            key,
            &format!(
                "CASE WHEN (SELECT cur_key FROM cur) IS NULL \
                      THEN {key} IS NULL AND ({at}, {id}) < {CUR} \
                      ELSE {key} IS NULL OR {key} {beyond} (SELECT cur_key FROM cur) \
                           OR ({key} = (SELECT cur_key FROM cur) AND ({at}, {id}) < {CUR}) END"
            ),
            &format!("{key} {order} NULLS LAST, {at} DESC, {id} DESC"),
        )
    }

    /// The page oldest first: the list's own index read backwards.
    pub fn oldest(&self) -> String {
        let (at, id) = (self.at, self.id);
        self.page(
            "NULL::text",
            &format!("({at}, {id}) > {CUR}"),
            &format!("{at} ASC, {id} ASC"),
        )
    }

    fn page(&self, key: &str, after: &str, order: &str) -> String {
        let Self {
            columns,
            from,
            filters,
            at,
            id,
            id_type,
            limit,
        } = self;
        let cursor = limit + 1;
        format!(
            "WITH cur AS MATERIALIZED (\
               SELECT {key} AS cur_key, {at} AS cur_at, {id} AS cur_id \
               FROM {from} WHERE {id} = ${cursor}::{id_type}) \
             SELECT {columns} FROM {from} \
             WHERE {filters} AND (${cursor}::{id_type} IS NULL OR {after}) \
             ORDER BY {order} LIMIT ${limit}"
        )
    }
}

const CUR: &str = "((SELECT cur_at FROM cur), (SELECT cur_id FROM cur))";

/// A closed set's place in `tokens`, as a sort key: the order the column's filter lists them in,
/// not the alphabet. A value outside the set has none and sorts last.
pub(crate) fn rank(column: &str, tokens: &[&'static str]) -> String {
    format!(
        "array_position(ARRAY['{}']::text[], {column})",
        tokens.join("','")
    )
}

/// Text as a sort key: case aside, and by code point so the order does not depend on the locale
/// the database was created with.
pub(crate) fn text(expr: &str) -> String {
    format!("(lower({expr}) COLLATE \"C\")")
}

/// Whether an empty page is the end of the list: an error when `cursor` names a row that is gone.
/// `table` is a literal of the caller's.
pub(crate) async fn check_cursor<I>(
    pool: &PgPool,
    table: &'static str,
    cursor: Option<I>,
) -> anyhow::Result<()>
where
    I: for<'q> sqlx::Encode<'q, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + 'static,
{
    let Some(id) = cursor else {
        return Ok(());
    };
    let sql = format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = $1)");
    let there: bool = sqlx::query_scalar(&sql).bind(id).fetch_one(pool).await?;
    if there {
        Ok(())
    } else {
        Err(CursorGone.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARTS: PageParts<'static> = PageParts {
        columns: "id",
        from: "log",
        filters: "($1::text IS NULL OR a = $1)",
        at: "at",
        id: "id",
        id_type: "uuid",
        limit: 2,
    };

    /// The cursor and the `ORDER BY` name the same columns in the same direction, or paging drops
    /// rows without an error.
    #[test]
    fn the_cursor_runs_the_way_the_order_does() {
        let asc = PARTS.by("k", SortDir::Asc);
        assert!(asc.contains("ORDER BY k ASC NULLS LAST, at DESC, id DESC LIMIT $2"));
        assert!(asc.contains("k > (SELECT cur_key FROM cur)"));
        let desc = PARTS.by("k", SortDir::Desc);
        assert!(desc.contains("ORDER BY k DESC NULLS LAST, at DESC, id DESC LIMIT $2"));
        assert!(desc.contains("k < (SELECT cur_key FROM cur)"));
        for sql in [&asc, &desc] {
            assert!(
                sql.contains("(at, id) < ("),
                "ties stay newest first: {sql}"
            );
        }
        let oldest = PARTS.oldest();
        assert!(oldest.contains("ORDER BY at ASC, id ASC LIMIT $2"));
        assert!(oldest.contains("(at, id) > ("));
    }

    /// The WebUI names each column's `sort` token in a map of its own. A token here that no column
    /// sends, or one sent that this refuses with a 400, fails here.
    #[test]
    fn the_web_sends_exactly_these_tokens() {
        let sent = |file: &str, map: &str| {
            let body = file.split(map).nth(1).expect("the token map");
            let body = body.split('{').nth(1).unwrap().split('}').next().unwrap();
            let mut out: Vec<String> = body
                .split('\'')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect();
            out.sort();
            out
        };
        let ours = |tokens: &[&'static str]| {
            let mut out: Vec<String> = tokens.iter().map(|t| (*t).to_owned()).collect();
            out.push("at".to_owned());
            out.sort();
            out
        };
        assert_eq!(
            sent(
                include_str!("../../../../web/src/pages/historyQuery.ts"),
                "HISTORY_SORT_TOKENS"
            ),
            ours(crate::alerts::history::HistorySort::TOKENS)
        );
        assert_eq!(
            sent(
                include_str!("../../../../web/src/pages/deliveryLogQuery.ts"),
                "DELIVERY_SORT_TOKENS"
            ),
            ours(crate::alerts::notification_log::DeliverySort::TOKENS)
        );
        assert_eq!(
            sent(
                include_str!("../../../../web/src/troubleshoot/findingsQuery.ts"),
                "FINDING_SORT_TOKENS"
            ),
            ours(crate::analysis::FindingSort::TOKENS)
        );
    }

    #[test]
    fn a_rank_follows_the_list_it_is_given() {
        assert_eq!(
            rank("severity", &["crit", "warn"]),
            "array_position(ARRAY['crit','warn']::text[], severity)"
        );
    }
}
