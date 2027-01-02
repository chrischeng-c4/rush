# Rush `gcloud` OAuth Client 建立指南（GCP 專案：Rustation）

本指南給 Rush 維護者使用，說明如何建立 Google Cloud 專案 **Rustation**、設定 OAuth 同意畫面（Google Auth Platform）、建立桌面型（Desktop app）OAuth Client，以及建立後如何驗證 PKCE 無密鑰流程並填入程式碼。

規格背景與決定見 [docs/issues/040-gcloud-native.md](issues/040-gcloud-native.md#43-oauth-client2027-01-01-維護者決定a)。

> **安全提醒：**
> - **絕對不要把 `client_secret` 或下載的 `client_secret_*.json` 貼到聊天室、GitHub Issue、PR 留言，也不要提交進 Git repository。**
> - 自 2025 年起，Google Cloud Console 只在建立 OAuth Client 的當下顯示並允許下載一次 `client_secret`（之後只顯示末 4 碼）。請直接下載並保存於本機密碼管理器或 Google Cloud Secret Manager。

---

## 步驟 1：建立 GCP 專案 `Rustation`

1. 開啟 [Google Cloud Console](https://console.cloud.google.com/)，登入維護者的 Google 帳號。
2. 點選上方工具列的專案選擇器，按 **New Project（新增專案）**。
3. **Project name（專案名稱）** 輸入：`Rustation`。
4. **Project ID** 可沿用系統建議或自訂全域唯一的 ID（例如 `rustation-oauth`），建立後記下 Project ID。
5. **Organization / Location** 依需求選擇（個人帳號維持 No organization 即可），按 **Create（建立）**。
6. 等專案建立完成後，在上方專案選擇器切換至 **Rustation**。

---

## 步驟 2：設定 Google Auth Platform（OAuth 同意畫面）

Google Cloud Console 已將舊版「OAuth consent screen」整合至 **Google Auth Platform**。

1. 在左側選單開啟 **APIs & Services → OAuth consent screen**（或直接前往 **Google Auth Platform → Overview**），按 **Get started（開始使用）**。
2. **App Information（應用程式資訊 / Branding）**：
   - **App name（應用程式名稱）**：`Rush`（這會顯示在使用者瀏覽器的 Google 授權同意畫面上）。
   - **User support email（使用者支援電子郵件）**：選擇維護者的聯絡信箱。
3. **Audience（目標對象）**：
   - 選擇 **External（外部）**，讓任何 Google 帳號的使用者都能登入。
   - **Publishing status**：初始為 **Testing（測試中）**。測試模式下僅「Test users（測試使用者）」清單中的帳號可以登入，最多 100 名；確認運作正常並完成必要驗證後再切換為 **In production（正式版）**。
   - **與 `gws` 共用專案的提醒**：依 Google 官方 [OAuth API Verification FAQs](https://support.google.com/cloud/answer/9110914)，同意畫面、範圍驗證與未驗證的 100 人上限皆以 **GCP 專案**為單位。若未來 `gws` 也共用 `Rustation`，兩者會共用驗證狀態與名額（而 `gws` 常用的 Drive/Gmail 屬敏感或受限範圍，審核門檻較高）。若希望 `gcloud` 與 `gws` 分開審核，應另建獨立專案。
4. **Contact Information（聯絡資訊）**：填入維護者電子郵件，勾選同意 Google API Services User Data Policy，按 **Create**。

---

## 步驟 3：在 Data Access 設定範圍（Scopes）並確認分類

1. 在左側選單前往 **Google Auth Platform → Data Access（資料存取）**，按 **Add or remove scopes（新增或移除範圍）**。
2. 手動加入或勾選下列 `gcloud` 登入會用到的範圍：
   - `openid`
   - `https://www.googleapis.com/auth/userinfo.email`
   - `https://www.googleapis.com/auth/cloud-platform`
   - `https://www.googleapis.com/auth/appengine.admin`
   - `https://www.googleapis.com/auth/sqlservice.login`
   - `https://www.googleapis.com/auth/compute`
   - （選用，僅支援 `--enable-gdrive-access` 時才需要）`https://www.googleapis.com/auth/drive`
3. **記錄範圍分類**：加入後，畫面會自動將各範圍歸類到 **Your non-sensitive scopes**、**Your sensitive scopes** 或 **Your restricted scopes**。請確認 `cloud-platform` 落在哪一區並回報更新至 `040` 規格（若屬敏感／受限範圍，正式公開前需要提交 Google OAuth App Verification）。
4. 按 **Save（儲存）**。
5. 若目前仍處於 **Testing（測試中）** 狀態，請前往 **Audience → Test users** 加入維護者用來測試的 Google 帳號。

---

## 步驟 4：建立桌面型（Desktop app）OAuth Client

1. 前往 **Google Auth Platform → Clients（用戶端）**，按 **Create client（建立用戶端）**。
2. **Application type（應用程式類型）**：選擇 **Desktop app（桌面應用程式）**。
   - 桌面型 client 原生支援本機回環重導位址（`http://127.0.0.1:<port>` 與 `http://localhost:<port>`），不需要手動填寫 Authorized redirect URIs。
3. **Name（名稱）**：例如 `Rush gcloud CLI`。
4. 按 **Create（建立）**。
5. 建立完成彈窗會顯示 **Client ID**（結尾為 `.apps.googleusercontent.com`）與 **Client secret**：
   - 複製 **Client ID**（此值屬於公開識別碼，可以寫進程式碼）。
   - 點選 **Download JSON** 下載本機備份並放入密碼管理器或受保護的本機目錄（權限設為 `0600`），**不要提交到 Git，也不要貼到聊天或 Issue**。

---

## 步驟 5：實測 PKCE 下省略 `client_secret` 是否可通過

依 Google 官方文件 [OAuth 2.0 for Desktop Apps](https://developers.google.com/identity/protocols/oauth2/native-app)，桌面型 client 屬於公開用戶端，在 token 換發（`authorization_code`）與更新（`refresh_token`）的參數表中 `client_secret` 標示為 **Optional**。然而 Google Cloud Console 仍會為 Desktop app 產生 `client_secret`，且實務上 `oauth2.googleapis.com/token` 過去曾回傳 `invalid_request: client_secret is missing.`。

建立 client 後，請在本機暫存設定目錄實測一次，不要污染平常用的 `~/.config/gcloud`：

```sh
# 1. 建立暫存設定目錄，確認不帶 client_secret 的純 PKCE 流程
export CLOUDSDK_CONFIG="$(mktemp -d)"

# 2. 用只含 client_id 的檔案測試（不放真實 secret）
cat > "$CLOUDSDK_CONFIG/test-client.json" <<'EOF'
{
  "installed": {
    "client_id": "<填入剛建立的-CLIENT-ID>.apps.googleusercontent.com",
    "auth_uri": "https://accounts.google.com/o/oauth2/auth",
    "token_uri": "https://oauth2.googleapis.com/token"
  }
}
EOF
chmod 600 "$CLOUDSDK_CONFIG/test-client.json"

# 3. 執行 Rush 原生登入（完成後會把新 access token 快取在 access_tokens.db）
rush -c 'gcloud auth login --client-id-file="$CLOUDSDK_CONFIG/test-client.json"'

# 4. 驗證真的走過一次 refresh_token（不要直接印出 token 值！）
#    登入後立刻執行 print-access-token 只會命中快取（refresh 請求數為 0），
#    因此請先清除暫存目錄內的 access_tokens.db 快取列，再呼叫一次並只確認成功與非空。
python3 -c '
import os, sqlite3
db = os.path.join(os.environ["CLOUDSDK_CONFIG"], "access_tokens.db")
con = sqlite3.connect(db)
con.execute("DELETE FROM access_tokens")
con.commit()
con.close()
'
rush -c 'gcloud auth print-access-token' >/dev/null && echo "refresh succeeded (token hidden)"
```

觀察結果：
- **若換發與清除快取後的 `gcloud auth print-access-token` 皆成功（exit 0）：** 代表 Google 線上端點接受該 Desktop client 僅用 PKCE（無 `client_secret`）完成授權碼換發與 refresh，只需把公開的 **Client ID** 填入程式碼即可。
- **若 Google 回傳 `client_secret is missing`：** 代表 Google 線上端點對該 Desktop client 仍強制要求 `client_secret`。因本專案規定不得將任何 `client_secret` 寫入 repo，請由維護者決定採用哪種方案（例如要求使用者透過 `--client-id-file` 或本機設定檔提供自己的 client JSON，或評估其他認證架構）。

完成測試後記得清除暫存目錄（並可至 [Google 帳號第三方存取設定](https://myaccount.google.com/permissions) 撤銷測試授權）：

```sh
rm -rf "$CLOUDSDK_CONFIG"
```

---

## 步驟 6：將公開 Client ID 填入 Rush

若步驟 5 確認無密鑰 PKCE 運作正常，只需編輯一處常數：

- 檔案：[src/gcloud/login.rs](../src/gcloud/login.rs)
- 常數：`pub(crate) const RUSH_OAUTH_CLIENT_ID: &str = "";`

將 `""` 改為步驟 4 取得的公開 Client ID（例如 `"123456789012-xxxx.apps.googleusercontent.com"`）。**不要填入任何 `client_secret`。**

### 本機或使用者自備 client（備案）

在 `RUSH_OAUTH_CLIENT_ID` 尚未填入前，或使用者希望改用自己的 OAuth client 時，可使用：

- `gcloud auth login --client-id-file=/path/to/client_secret.json`
- `gcloud auth application-default login --client-id-file=/path/to/client_secret.json`

檔案須為 Google Cloud Console 下載的 `"installed"` 格式 JSON，並建議將權限設為 `0600`。
