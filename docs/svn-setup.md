# 以 BigEdit 作為 SVN 的比對 / 合併工具

以下以 `C:\Tools\bigedit.exe` 為例，請換成實際路徑。

## TortoiseSVN
設定 → 比對工具（Diff Viewer）→ 外部：
```
"C:\Tools\bigedit.exe" --diff %base %mine --title1 %bname --title2 %yname
```

設定 → 合併工具（Merge Tool）→ 外部：
```
"C:\Tools\bigedit.exe" --merge %theirs %base %mine -o %merged --title1 %tname --title2 %bname --title3 %yname
```
- 只填 exe 路徑、不填參數時，TortoiseSVN 會傳入 `%base %mine`，同樣以比對畫面開啟（沒有標題）。合併工具一定要填上面的參數。
- 合併畫面：左 = theirs、中 = 合併結果（以 base 為初始內容並自動合併）、右 = mine。
- 「完成並存檔」把結果寫到 `%merged` 並關閉視窗；之後在 TortoiseSVN 標記為已解決。

## svn 命令列
設定檔：Windows 為 `%APPDATA%\Subversion\config`，其他系統為 `~/.subversion/config`。
```
[helpers]
diff-cmd = C:\Tools\bigedit.exe
merge-tool-cmd = C:\Tools\bigedit.exe
```
- `svn diff`：svn 以 `-u -L 標題1 -L 標題2 舊檔 新檔` 呼叫，每個檔案開一個視窗，關閉後才換下一個。也可只在單次使用：`svn diff --diff-cmd C:\Tools\bigedit.exe`。
- 合併：`svn update` / `svn merge` 遇到衝突時選 `(l) launch tool`，svn 以 `BASE THEIRS MINE MERGED WCPATH` 呼叫。存檔後結束碼為 0，svn 會使用合併結果；未存檔就關閉時結束碼為 1，衝突保持未解決。

## 命令列格式
```
bigedit --diff A B [C] [--title1 名稱] [--title2 名稱] [--title3 名稱]
bigedit A B [C]                                      只給 2 或 3 個路徑也是比對（4 個以上為參數錯誤）
bigedit -u -L 標題1 -L 標題2 A B                      svn diff-cmd 格式（有 -L 即視為此格式，其他 - 開頭的選項忽略）
bigedit --merge THEIRS BASE MINE -o MERGED [--title1..3 名稱]
bigedit --svn-merge BASE THEIRS MINE MERGED WCPATH    svn merge-tool-cmd 格式（只給 5 個路徑時自動視為此格式）
```
- 不存在或空的檔案（新增 / 刪除的檔案）當作空白內容。
- 結束碼：合併模式已儲存 0、取消或未儲存 1；比對模式 0；參數錯誤或無法啟動 2（以對話框顯示原因）。
