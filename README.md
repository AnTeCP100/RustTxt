# BigEdit

<img src="assets/icon.png" width="64" align="right" alt="BigEdit">

BigEdit 是用 Rust 寫的 Windows 文字編輯器，可以開啟、搜尋、編輯數 GB 的大檔，也有比對 / 合併模式，可以取代 TortoiseSVN 的比對與合併工具。

- **大檔**：開檔不必整個讀進記憶體，2 GB 的檔案也能馬上開啟、捲動、編輯。
- **兩種介面**：圖形介面（egui）與終端機介面（crossterm）。
- **比對 / 合併**：雙欄或三欄比對、直接貼上文字比對、三方合併、語法上色，可直接當 SVN 的 diff / merge 工具。
- **二進位比對**：兩個檔案以十六進位並排，逐位元組比較，數 GB 的檔案也能比對。
- **多分頁**：一般檔案用編輯器模式（CR / LF / CRLF、語法上色），大檔用大檔模式；記住上次開啟的分頁，偵測外部修改。
- **介面語言**：繁體中文、英文。

目前版本：2.4（見 [CHANGELOG.md](CHANGELOG.md)）。

![比對模式](docs/images/compare.png)

## 功能

### 一般模式
- 開啟數 GB 的檔案：以 mmap 唯讀映射原檔，編輯內容記在 piece table，背景執行緒建立行索引。
- 搜尋：往下 / 往上（F3 / Shift+F3）、大小寫需一致可選、標亮畫面上所有符合處。2 GB 的檔案找不到的字，全檔掃描約 0.14 秒。
- 搜尋全部：以行列出結果，可設定起點、方向、行數；在背景執行，可以取消、分批接續。
- 跳至行、二進位模式（十六進位檢視與搜尋）。
- 背景存檔：顯示進度，可以取消。保留原檔屬性（建立時間、壓縮、ACL、替代資料流），存檔前會檢查磁碟空間；可選擇保留 `.bak`。
- 行選取區：點最左側的灰色窄欄或行號選取整行，拖曳選取多行。
- 工具列、Ctrl+滾輪調整字型大小；設定存在 `%APPDATA%\BigEdit\bigedit.ini`（exe 旁已有 `bigedit.ini` 時用那一份）。

### 檔案總管右鍵選單
- `BigEdit >` 子選單：`Open with BigEdit`、`Queue for Comparison`、`Compare File(n)`、`Clear Comparison Queue`。
- 先對 1 或 2 個檔案選 Queue，再對另一個檔案選 Compare File，開啟 2 或 3 欄比對。佇列最多 2 個。
- 安裝時可勾選加入，或在程式的「設定」中開關；只影響目前使用者，立即生效。

### 比對模式
- 可直接貼上兩段文字比對，不必存成檔案。
- 雙欄（左｜右）或三欄（左｜中｜右，以中間欄為基準）比對。各欄只顯示真實的行，欄與欄之間以連接線對應差異（以畫面中間對齊），右側有差異總覽條。
- 修改的段落會逐行配對（不受縮排影響），配對到的行左右對齊，多出來的行標為新增 / 刪除；兩邊行數不同時不會整段都算不同。
- 行內標出改動的字元 / 單字；可忽略空白（行首尾 / 全部）、大小寫、換行符號（CRLF / LF）、空行。預設忽略換行符號與行首、行尾的空白。
- 每段差異都可以一鍵複製到另一邊；各欄可直接編輯，修改後立即重新比對。
- 自動偵測編碼（UTF-8 / UTF-16 / Big5 / GBK / Shift-JIS…），存檔時以原本的編碼、BOM、換行格式寫回。
- 語法上色：C/C++、C#、Java、JavaScript、Python、SQL、Rust 等，依副檔名判斷；差異以底色標示。
- 三方合併（SVN 解衝突）：只有一邊改過的段落自動合併，衝突以紅色標出，可以用左邊、用右邊、兩者都要，或手動編輯。

### 二進位比對
- 左右兩欄十六進位並排，同一位移逐位元組比較（不做插入 / 刪除對齊），唯讀。
- 進入方式：比對的檔案中有二進位檔時自動切換；文字比對中兩欄都開啟檔案時按 Ctrl+B 或工具列的二進位按鈕，再按一次改回文字比對。只支援 2 個檔案。
- 以 mmap 開檔、背景執行緒比對，不受文字比對的 10 MB 上限限制；比對中即可捲動與瀏覽已找到的差異。
- 不同的位元組、只有一邊有的位元組（檔案大小不同時）、含差異的列各有底色；右側總覽條標出差異位置，可點擊跳轉。
- 兩欄同步捲動；差異導覽（與文字比對相同的快捷鍵）、十六進位搜尋、跳至位移。
- 狀態列顯示比對進度、差異段數、不同的位元組數、兩檔大小與游標位移。

## 下載與建置

需要 [Rust](https://www.rust-lang.org/tools/install) 穩定版（開發時使用 1.95），Windows 10 / 11。

```
cargo build --release
```

產生的 `target\release\bigedit.exe` 是單一執行檔（約 17 MB），不需要安裝，複製到任何資料夾就能使用。正式版使用 fat LTO，編譯約 10–15 分鐘；開發測試請用下方的 `release-fast`。

### 安裝程式

需要 [Inno Setup 7](https://jrsoftware.org/isdl.php)。先 `cargo build --release`，再執行：

```
ISCC installer\bigedit.iss
```

產生 `installer\Output\BigEdit-Setup-<版本>.exe`。安裝到 `C:\Program Files\BigEdit`（需要管理員權限），可選擇加入右鍵選單；從「設定 → 應用程式」解除安裝，會清除右鍵選單、程式檔案與 `%APPDATA%\BigEdit`。

## 使用方式

```
bigedit                          開啟圖形介面
bigedit --gui [檔案]             以圖形介面開啟檔案
bigedit <檔案>                   以終端機介面開啟
bigedit --diff A B [C]           比對 2 或 3 個檔案（只給 2 或 3 個路徑也可以）；二進位檔自動用二進位比對
bigedit --merge THEIRS BASE MINE -o MERGED
                                 三方合併，結果寫到 MERGED
bigedit --version                顯示版本
bigedit --queue <檔案>           加入比對佇列（最多 2 個）
bigedit --compare-queued <檔案>  佇列中的檔案與此檔案比對，並清空佇列
bigedit --clear-queue            清除比對佇列
bigedit --shell-register         加入右鍵選單（目前使用者）
bigedit --shell-unregister       移除右鍵選單
```

比對與合併可以用 `--title1` / `--title2` / `--title3` 指定各欄標題。合併模式的結束碼：已存檔為 0，取消或未存檔為 1，參數錯誤為 2。

### 搭配 SVN

TortoiseSVN（設定 → 外部程式）：

```
比對：bigedit.exe --diff %base %mine --title1 %bname --title2 %yname
合併：bigedit.exe --merge %theirs %base %mine -o %merged --title1 %tname --title2 %bname --title3 %yname
```

比對工具只填 exe 路徑、不填參數也能用（TortoiseSVN 會傳入兩個檔案路徑），但欄標題會是暫存檔名。svn 命令列的 `--diff-cmd`（`-u -L 標題 -L 標題 A B`）與 `merge-tool-cmd`（5 個路徑）格式會自動辨識。詳細設定見 [docs/svn-setup.md](docs/svn-setup.md)。

## 快捷鍵

| 功能 | 按鍵 |
|---|---|
| 開啟 / 儲存 / 另存新檔 | Ctrl+O / Ctrl+S / Ctrl+Shift+S |
| 復原 / 重做 | Ctrl+Z / Ctrl+Y |
| 搜尋 / 下一個 / 上一個 | Ctrl+F / F3 / Shift+F3 |
| 搜尋全部 | Ctrl+Shift+F |
| 跳至行 | Ctrl+G |
| 二進位模式（一般模式）/ 二進位比對（比對模式） | Ctrl+B |
| 字型大小 | Ctrl++ / Ctrl+- / Ctrl+滾輪 |
| 上一個 / 下一個差異 | Alt+↑ / Alt+↓（Shift+F7 / F7） |
| 第一個 / 最後一個差異 | Alt+Home / Alt+End |
| 目前差異複製到右邊 / 左邊 | Alt+→ / Alt+← |
| 上一個 / 下一個衝突 | Shift+F8 / F8 |

## 文件

- [CHANGELOG.md](CHANGELOG.md)：版本紀錄
- [docs/compare-spec.md](docs/compare-spec.md)：比對模式規格
- [docs/svn-setup.md](docs/svn-setup.md)：SVN 設定

## 開發

```
cargo build --profile release-fast 開發測試用：最佳化但不做 LTO，改一行後重編約 20 秒
                                   （target\release-fast\bigedit.exe）
cargo test                         單元測試
cargo run --release -- --gen big.txt 2048
                                   產生 2 GB 測試檔
cargo run --release -- --bench big.txt
                                   效能測試（不修改原檔）
cargo run --example gen_syntax     重新產生語法上色主題 assets/themes.themedump
```

| 目錄 | 內容 |
|---|---|
| `src/core/` | 緩衝區（mmap + piece table）、搜尋、存檔 |
| `src/compare/` | 比對引擎、二進位比對、三方合併、編碼偵測 |
| `src/gui/` | 圖形介面 |
| `src/tui/` | 終端機介面 |
| `src/shell.rs` | 右鍵選單（登錄機碼）與比對佇列 |
| `installer/` | Inno Setup 安裝程式腳本 |

使用的主要套件：eframe / egui、memmap2、similar、encoding_rs、chardetng、syntect、crossterm。

## 授權

[MITNC-1.0](LICENSE)。

工具列圖示來自 [Phosphor Icons](https://phosphoricons.com/)（MIT，見 `assets/icons-LICENSE.txt`）。
