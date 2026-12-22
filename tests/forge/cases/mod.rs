//! 比對案例。一個指令群組一個檔案。

mod gh_api;
mod gh_issue;
mod gh_missing;
mod gh_pr;
mod glab_api;
mod glab_issue;
mod glab_missing;
mod glab_mr;

pub struct Case {
    pub tool: &'static str,
    pub name: &'static str,
    pub args: &'static [&'static str],
    /// 寫到工作目錄的檔案。
    pub files: &'static [(&'static str, &'static str)],
    pub routes: &'static [Route],
    pub rush: Rush,
    /// stdout 接在終端機。
    pub tty: bool,
    /// 原版送出請求的順序是否固定。
    pub order: Order,
    /// 這個案例刻意給它錯誤值的參數（長名稱）；不是就空字串。
    pub bad_value: &'static str,
}

/// 假伺服器的一個回應。
#[derive(Clone, Copy)]
pub struct Route {
    pub method: &'static str,
    /// 含查詢字串時要完全相同，不含時比對路徑。
    pub path: &'static str,
    /// 請求內文要含有的文字。
    pub body_has: &'static str,
    /// 空字串表示不回應就斷線。
    pub status: &'static str,
    /// `{base}` 換成假伺服器的位址。
    pub headers: &'static [(&'static str, &'static str)],
    pub reply: &'static str,
}

/// 原版送出請求的順序；不固定的部分在比較前排序。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    /// 固定。
    Sent,
    /// 相鄰的讀取同時送出；寫入的順序固定。
    ReadsMixed,
    /// 寫入也同時送出。
    Mixed,
}

/// rush 執行同一案例時的預期。
#[derive(Debug)]
pub enum Rush {
    /// rush 自己執行；列出的欄位和原版不同，其他相同。
    /// 只讀取的案例不比較 `requests`（026 第 6.2 節），所以不會列出它。
    Native(&'static [&'static str]),
    /// rush 交給原版。
    Delegated,
}

pub const CASE: Case = Case {
    tool: "gh",
    name: "",
    args: &[],
    files: &[],
    routes: &[],
    rush: Rush::Native(&[]),
    tty: false,
    order: Order::Sent,
    bad_value: "",
};

pub const fn route(method: &'static str, path: &'static str, reply: &'static str) -> Route {
    Route {
        method,
        path,
        body_has: "",
        status: "200 OK",
        headers: &[],
        reply,
    }
}

/// `gh` 的 GraphQL 請求，用內文的一段文字分辨。
pub const fn graphql(body_has: &'static str, reply: &'static str) -> Route {
    Route {
        body_has,
        ..route("POST", "/graphql", reply)
    }
}

pub fn all() -> Vec<&'static Case> {
    [
        gh_api::CASES,
        gh_issue::CASES,
        gh_missing::CASES,
        gh_pr::CASES,
        glab_api::CASES,
        glab_issue::CASES,
        glab_missing::CASES,
        glab_mr::CASES,
    ]
    .into_iter()
    .flatten()
    .collect()
}
