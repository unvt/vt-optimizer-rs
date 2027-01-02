# SPEC.md — vt-optimizer-rs

* Project: **vt-optimizer-rs**
* Type: Single-binary CLI + Rust SDK (library)
* Status: Draft (living spec)
* Compatibility baseline: vt-optimizer 準拠（入出力境界・メタデータ方針・警告方針・簡略化の挙動の方向性）

## 0. 概要

vt-optimizer-rs は、**Mapbox Vector Tiles (MVT)** を格納した **MBTiles / PMTiles** を対象に、以下を行うツールチェイン（CLI/SDK）です。

1. **検査 (inspect)**: タイルサイズ・分布・レイヤー/フィーチャー統計を可観測化
2. **最適化 (optimize)**: Style（Mapbox/MapLibre）解釈に基づき、**不要レイヤー削除 + filter 解釈による feature 単位削除**
3. **簡略化 (simplify)**: 指定条件でジオメトリ頂点を減らし、サイズ/描画負荷を抑制

本プロジェクトは **planet 規模の MBTiles** を前提とし、**読み取り並列 + 単一 writer 集約**のストリーミング処理を基本路線とします。SQLite の WAL モードは「readers が writer をブロックしにくい」性質があり、並列読み取りと単一書き込みの設計と相性が良い、という立場を取ります。

---

## 1. ゴール / 非ゴール

### 1.1 ゴール

* 入出力フォーマット

  * 入力: **MBTiles v1.3 相当（vt-optimizer 互換運用）**, **PMTiles v3（ローカルファイル）**
  * 出力: **MBTiles / PMTiles v3**
  * 出力フォーマットはユーザーが指定可能。デフォルトは入力と同一（ただし出力ファイル名拡張子が明示ならそれに従う“ffmpeg 的”挙動）。
* 品質基準（デフォルト）

  * `--max-tile-bytes` デフォルト **1,250KB**（= 1,250 * 1024 bytes）
  * 超過は **エラーではなく警告**（vt-optimizer 準拠）。
* Style 解釈（最適化）

  * Mapbox Style Spec / MapLibre Style Spec を解釈
  * **filter 式を評価し、filter を通らない feature を削除**
  * filter 仕様上の制約を遵守：

    * 「一致する feature のみ表示」という意味論（= それ以外は prune 対象）
    * zoom 式は整数 zoom で評価
    * filter 内の `feature-state` は非対応（= 仕様上 filter で使えない）
  * 未対応の式に遭遇した場合は **“何もしない（残す）”** を原則にする（保守的 pruning）。
* 性能（目標 SLO）

  * 92GB の planet.mbtiles を 32 vCPU / 96GB RAM / NVMe で **6時間程度以内**（目標）
  * ストリーミング処理 + 読取り並列 + 単一 writer 集約
* 配布形態

  * **単一バイナリ CLI** を主軸（高ポータビリティ）
  * 同一実装コアを **SDK（Rust crate）** として提供

### 1.2 非ゴール

* HTTP Range 前提のリモート入力（S3 等）は **考慮しない**（ローカルファイルのみ）。
* 対話 UI（Inquirer 的なもの）は **提供しない**。古き良き CLI（引数 + stdout/stderr）。
* Style の paint/layout の全表現を完全再現（レンダラ互換の厳密さ）は当面非ゴール。prune のために必要な範囲から段階的に拡張する。

将来検討:

* 互換モード向けに WAL 無効化オプションを追加する。
* PMTiles v2 の読み取り対応を追加する。

---

## 1.3 マイルストーン

超細かいマイルストーンは `docs/MILESTONE.md` に分離した。

## 2. 用語

* **Tile key**: `z/x/y`（内部表現は XYZ）
* **MBTiles tile_row**: TMS 由来の Y 反転を前提（後述）
* **MVT**: Mapbox Vector Tile（PBF）。extent は 4096 が一般的。
* **Style layer**: Mapbox/MapLibre style JSON の `layers[]`

---

## 3. 入出力フォーマット

`copy`、`optimize`、`simplify` は入出力が同一ファイルの場合、書き込み前にエラーを返す。別名のハードリンクとシンボリックリンクも対象とする。

### 3.1 MBTiles

* SQLite コンテナで、`tiles(zoom_level, tile_column, tile_row, tile_data)` を基本形（vt-optimizer 準拠）。
* `tiles` が view の場合や、normalized schema（map/images）でも、`tiles` view が提供される前提で透過的に扱う（実務上の互換性）。
* タイル座標の Y は **TMS（下原点）**の反転で格納される前提。XYZ との変換は以下：

  * `y_tms = (2^z - 1) - y_xyz`
* 内部表現は **XYZ**（z/x/y）に統一し、入出力境界で MBTiles 規約へ変換する。

### 3.2 PMTiles（v3）

MBTiles のコピーと変換では入力を読み取り専用で開く。出力の `tiles` または `map` に座標3列の一意制約を付ける。同じ画像を複数座標で参照する場合、正規化形式のコピーでは `images` の行を共有する。座標重複による書き込み失敗時は既存の出力を保持する。

MVT の属性を再構築する際はキー名順で書き出す。同じスタイルで再処理した際にハッシュ表の走査順によって出力が変わるのを防ぐ。

出力の内部圧縮とタイル圧縮は 1（非圧縮）、2（gzip）、3（Brotli）を共通で使用する。旧版の誤った圧縮番号は読み込み時に限り互換処理する。MBTiles からの変換で gzip と非圧縮が混在する場合はエラーとする。

* 入力/出力とも **PMTiles v3** を基本対象とする。
* PMTiles は「単一ファイルのタイルアーカイブ」で、一般にリモート Range を想定した設計だが、本仕様では **ローカルファイルとして読み書き** する。
* PMTiles は **read-only 形式**であり、原則「in-place 更新」ではなく「再生成」になる。

### 3.3 タイルデータ（MVT / MLT）

* `inspect`、`compare`、`layer-stats`、`optimize`、`simplify` は PMTiles v3 の `tile_type = 0x06` を MapLibre Tile（MLT）として読み取る。対応するレイヤータグは `0x01`。未対応のタグや破損データはデコード時にエラーを返す。
* `--include-layer-list` は選択されたタイルの地物数・頂点数を合算し、属性名と属性値はレイヤーごとに重複を除く。MLT の欠損値は除外し、共有辞書の属性名は接頭辞と接尾辞を連結する。
* PMTiles の `--tile z/x/y --summary` は XYZ 座標で MVT / MLT の単一タイルを集計する。`--layers` で指定した場合は合計も対象レイヤーに限定する。
* `inspect` の出力が単一タイルの集計とメタデータだけになる場合（`-z -x -y` の text 出力、`--stats tile_summary` など）、PMTiles と MBTiles のどちらでもアーカイブ全体を走査せず、対象タイルだけを読む。アーカイブ全体の統計を含む出力（`--stats` で絞らない JSON / NDJSON など）では従来どおり走査する。
* MLT は PMTiles v3 の入出力に対応する。MBTiles 内の MLT、MVT との相互変換は対象外。


* `.mvt` / `.pbf` は Protocol Buffers ベース。
* extent 4096 は事実上の標準として扱い、互換性を優先する。
* gzip 圧縮については “auto” を基本（vt-optimizer 互換）。

---

## 4. 機能仕様（CLI）

### 4.1 コマンド体系

```
vt-optimizer <command> [options] <input> [<output>]
```

互換 CLI（legacy）として、subcommand を省略した実行も許可する。

```
vt-optimizer -m <mbtiles> [-s <style.json>] [-o <output>] [-z <z> -x <x> -y <y> [-l <layer>] [-t <tolerance>]]
```

`<command>`:

* `compare` : PMTiles v3 同士の比較
* `layer-stats` : PMTiles v3 のレイヤー別・ズーム別・属性値別集計
* `inspect` : 統計・分布・サンプリング
* `optimize`: style ベース最適化（レイヤー削除 + feature 削除）
* `simplify`: ジオメトリ簡略化
* `copy`    : 変換のみ（MBTiles⇄PMTiles、再圧縮/正規化含む、任意）

互換 CLI の挙動:

* `-m` のみ: `inspect` と同等（text）
* `-m -s` / `-m -s -o`: `optimize` 相当（style-mode=vt-compat）
* `-m -z -x -y` のみ: `inspect` の tile info 相当
* `-m -z -x -y -t <tolerance>`: `simplify` 相当（`-l/--layer` 必須）

注記:

* `-t` 指定時に simplify に分岐する（本家 vt-optimizer と同等）。
* `-l/--layer` 未指定で `-t` を与えた場合はエラー（本家 vt-optimizer と同等）。

### 4.2 入出力フォーマット推定（ffmpeg 的挙動）

* 入力フォーマット：拡張子で推定（`.mbtiles` / `.pmtiles`）。不明なら `--input-format` 必須。
* 出力フォーマット：

  * `--output-format` があればそれを採用
  * なければ `<output>` の拡張子で推定
  * `<output>` が省略された場合、デフォルトは **入力と同一フォーマット**で、`<input>` にサフィックスを付与（例：`planet.mbtiles` → `planet.pruned.mbtiles`）
* `<output>` がファイル名として与えられた場合、拡張子優先（ffmpeg 風）。

### 4.3 共通オプション

* `--max-tile-bytes <bytes>`: デフォルト 1,250KB。超過は警告のみ。
* `--threads <n>`: ワーカ数（デフォルトは論理 CPU 数に基づく）
* `--readers <n>`: 読み取りスレッド数（デフォルトは `--threads` と同等）
* `--io-batch <n>`: 読み取り/処理キューの上限（タイル件数）
* `--read-cache-mb <mb>`: 読み取り側 SQLite cache サイズ（MB）
* `--write-cache-mb <mb>`: 書き込み側 SQLite cache サイズ（MB）
* `--drop-empty-tiles`: optimize 後に空タイルを出力しない（サイズ削減優先）
* `--checkpoint <path>` と `--resume` は未対応。指定した場合は入出力を開く前にエラー終了する。再試行は入力を修復した後に先頭から行う。第7章の再開仕様は将来の設計。
* `--log <level>`: `error|warn|info|debug|trace`
* `--report-format <text|json|ndjson>`: レポート出力形式（stdout）

### 4.4 inspect

目的：ボトルネックとなる zoom/領域/レイヤーを特定し、optimize/simplify の入力設計に資する。

出力（最低限）：

* 全体:

  * tile count
  * total bytes / mean / max
  * `max-tile-bytes` 超過タイル数（厳密カウント）
* zoom 別:

  * 同様の統計
* オプション:

  * `--histogram-buckets 10`（デフォルト 10）。同一サイズのタイルでも指定数の区間を返す。末尾の空区間は観測最大値を超えることがある。
  * `--topn <k>`: 最大タイル（サイズ）上位 k 件（z/x/y、bytes、layer count 等）
  * `--sample <count|ratio>`: サンプリングは **ズームごと**に適用する
  * `--include-layer-list`: レイヤー統計を出力する。

#### inspect と compare のレイヤー集計オプション

以下は単独でも併用でもレイヤー統計を有効にする。指定しない場合はバッファを含む従来の集計・出力を維持する。タイル数と格納バイト数には影響しない。

* `--in-tile-only`（別名 `--in-tile`）では点の x、y がともに `[0, extent)` の場合に数える。線と面はパートごとに外接矩形を求め、各軸で最大値が 0 より大きく最小値が extent 未満なら数える。面の判定には外周だけを使う。対象パートが 1 つ以上ある地物とその属性を 1 回数え、頂点は対象パートのものだけを数える。
* `--parts` は複数の点、線、面を個別に数える。内周は独立のパートに含めない。`inspect` の JSON には `part_count`、`compare` には `parts_a` と `parts_b` を追加する。
* `--length`（別名 `--line-length`）は線の各区間のユークリッド距離に `256 / extent` を掛けて合計する。面の周長は含めない。`--in-tile-only` 併用時は区間の中点が両軸とも `[0, extent)` にある場合だけ全長を加算する。中点や地物単位の長さは整数に丸めない。JSON の単位は px で、項目は `line_length_px` または `line_length_px_a` と `line_length_px_b`。
* `inspect` はファイル単位の `file_layers` が対象で、単一タイルの `tile_summary` は従来通り。新オプションを指定した NDJSON では `type=layer` の各行の `layer` に集計値を出力する。`compare --tile` は指定座標で同じ集計を行う。

### 4.5 optimize

MVT と MLT の PMTiles 最適化ではディレクトリ順に走査し、同一内容の連続区間をズームごとに評価する。出力先と同じディレクトリにタイル本体用の一時ファイルを作るため、出力ファイルに加えてその分の空き容量が必要。索引はメモリに保持する。

MVT の PMTiles でも `--drop-empty-tiles` を指定した場合は地物が残らなかった座標を省き、残った座標からヘッダーのズーム範囲を求める。全件削除時は最小・最大ともに 0 とする。
MVT の PMTiles でも最適化後に残ったレイヤーだけを `vector_layers` に含め、古い `tilestats` は除去する。独自フィールドは JSON 型を保持する。

MLT の場合、入力と同じタイル形式・圧縮方式（非圧縮、gzip、Brotli）で PMTiles に書き出す。

* `layer` と `vt-compat` はレイヤーの可視性を、既定の `layer+filter` は地物のフィルターも評価する。判定不能時は `--unknown-filter keep|drop` に従う。
* 残す地物が一部の場合のみ MLT に再エンコードする。地物 ID、座標、extent、属性を維持し、変更のないレイヤーは元のバイト列を使う。
* 複数のズームをまたぐ連続タイルはズームごとに評価する。既定では空になったタイルの座標も保持し、`--drop-empty-tiles` 指定時に除外する。
* 出力タイルからズーム範囲を再計算し、`vector_layers` の削除済みレイヤーと古い `tilestats` を除く。出力ディレクトリにタイル本体の一時ファイルと完成版を作成する。

入力：tileset + style JSON（任意）
出力：tileset（入力と同一フォーマットのみ）

主要仕様：

* `--report-format <text|json|ndjson>`: optimize のレポート出力形式（stdout）
  * json/ndjson では input/output の tile_count / total_tile_size_bytes / file_size_bytes /
    total_features / total_vertices と、最適化の差分サマリーを出力する
* レイヤー削除

  * style で参照されない `source-layer` は削除対象
  * zoom により可視でない layer はその zoom の tile から除外
* feature 削除（filter 解釈）

  * 同一 `source-layer` を複数 style layer が参照する場合、**可視な style layer の filter の論理和（OR）**で feature を残す
  * style layer に filter が無い場合は「全 feature を表示」とみなす（= 残す）
  * 未対応の式が含まれる場合は、該当 style layer は「判定不能」として **保守的に残す**（後述）

style 解釈はユーザーが選べる：

* `--style-mode layer`：未使用 layer の削除のみ
* `--style-mode vt-compat`：`layer` と同義（本家 vt-optimizer 互換。filter は無視）
* `--style-mode layer+filter`：layer 削除 + filter による feature 削除（既定）

### 4.6 simplify

* `--z`、`--x`、`--y` で指定した 1 タイルだけを出力する。`--layer` は複数指定でき、省略時は全レイヤーを残す。
* `--tolerance` はレイヤーのタイル座標単位。省略時または 0 以下では簡略化しない。正の値では距離による間引きと Douglas–Peucker 法を線とポリゴンの各リングに適用する。点は変更しない。
* 簡略化で面積がゼロになるリングや向きが反転するリングは元の形状を残す。隣接地物間のトポロジーは保証しない。
* MLT は PMTiles v3 のまま出力し、元の圧縮方式、地物 ID、属性、レイヤーごとの extent を維持する。変更のないレイヤーは元のバイト列を使う。出力ヘッダーの地理範囲と中心は指定した XYZ タイルに合わせる。
* 選択したレイヤーの地物数と処理前後の頂点数を標準出力に表示する。

---

#### 出力の公開

出力は同じディレクトリ内の一時ファイルに書く。MBTiles は SQLite の quick_check を実施し、既存の出力先には上書きしない。PMTiles は構造検査に成功した時点で出力先を置き換える。どちらもデコード検査には別途 `verify --deep` を使う。

#### MBTiles から PMTiles への copy

索引とメタデータを gzip で圧縮する。ヘッダーとルートは先頭 16 KiB に収め、必要に応じてリーフに分割する。リーフが空でもデータ開始位置をリーフのオフセットとして記録する。タイル本体は再圧縮しない。

#### PMTiles から MBTiles への copy

ルートとリーフをタイル ID 順に走査する。`run_length = 0` はリーフへの参照として処理し、タイル行を生成しない。正の長さの区間は本体を一度読み、区間内の各座標に同じバイト列を 1 行ずつ格納する。リーフ領域外を指す参照はエラーとする。

### 4.7 compare

`vt-optimizer compare a.pmtiles b.pmtiles` で A を基準に B との差（B − A）を表示する。

* ファイル全体のサイズと、XYZ ごとの格納バイト数を区別する。後者は同じデータを参照する座標も個別に数える。
* ディレクトリをタイル ID 順に照合し、共通座標と片方だけの座標をズーム別に集計する。既定ではタイル本体を読まない。
* `--topn N` は片方だけにある座標の例と、共通座標のサイズ差の絶対値上位を各 N 件まで表示する（既定 10、0 で省略）。
* `--zoom Z` と `--tile Z/X/Y` は排他的。対象を限定してもファイルサイズは全体を示す。
* `--include-layer-list` または `--tile` で MLT / MVT をデコードし、各入力で選択された全座標の地物数と頂点数をレイヤー名ごとに比較する。属性や形状の同一性は判定しない。
* `--content` は共通座標のタイル本体を読み、格納バイト一致（`identical`）、解凍後バイト一致（`same_decompressed`）、不一致（`different`）をズーム別に集計し、不一致座標を `--topn` 件まで表示する。JSON では `content` に格納する（未指定時は省略）。`--zoom` および `--tile` と併用できる。
* `--report-format text|json`（既定 text）。差があっても比較成功時は終了コード 0 とする。

### 4.8 layer-stats

`vt-optimizer layer-stats A.pmtiles [B.pmtiles]` は MVT / MLT を読み、レイヤーごとに合計、ズーム別の値、属性値別の値を表示する。2 入力時は A/B も表示し、B が 0 の場合は `-` とする。

* `--zoom Z` は 0〜31 の単一ズームに限定する。連続するタイル ID はズーム境界で分割し、座標数を乗じる。
* `--layers streets,buildings` は指定した名前のレイヤーだけを集計する。省略時は全レイヤーが対象。`--dump` とは併用できない。
* `--keys class,kind` はキーごとに独立して `key=value` を集計する。既定キーは CLI ヘルプを参照。
* 既定では `inspect --in-tile-only` と同じ条件で地物を数える。`--with-buffer` でバッファを含める。
* `--by-zoom-value` で `by_zoom_value[zoom][key][value] = [A, B]` を追加する。キーと値に `=` があっても区別できる。
* `--parts`（パート数）、`--length`（線長）、`--area`（面積）は排他的。線長と面積は 256 px 換算で地物ごとに四捨五入する。線分の中点は座標値の小数部を切り捨ててから判定する。面積は各リングをタイル境界でクリップし、内周分を引く。バッファを含める場合は中点判定とクリップを省く。
* `--spill-values` は一時 SQLite に属性値を集計し、値を順に出力する。レイヤー・ズーム・キーと順位表はメモリに残る。`--dump`、`--max-values` と併用不可。メモリ集計・SQLite 集計のいずれも符号なし64ビット整数まで扱い、加算が上限を超える場合はエラーとする。
* `--max-values N` は各レイヤーの異なる `key=value` の数を A・B 合算で制限する。既定は無制限。上限を超えると部分集計を出さずエラー終了する。
* `--dump Z/X/Y/LAYER` はバッファも含め、指定属性と各パートの点数、長さ（px）、始終点（extent 4096 換算）を表示する。面は外周を対象とする。
* `--top-tiles N` は2入力でレイヤーごとに共通座標の差（同値を除く）、Aのみ、Bのみを別々に出力する。B−Aの絶対値降順、同点はタイルID昇順。欠損座標は null（差の算出時のみ0）、存在する座標で対象レイヤーがない場合は0。XYZとレイヤー名は `--dump` に使える。
* `--report-format json` はレイヤー名をキーに `total`、`by_zoom`、`by_value` の各値を [A, B] で返す。欠損は 0 とする。dump は入力順に地物配列を 2 つ返す。

並列レイヤー集計（inspect、compare、layer-stats）は256件または格納サイズの累計が16 MiBに達するとバッチを処理する。最後の1件分は超過し得る。1タイルの格納サイズと展開サイズはそれぞれ64 MiBまでとし、超過時は座標付きでエラーを返す。

### 4.9 verify

`verify <input>` は読み取り専用で構造を検査し、異常時は非ゼロ終了する。PMTiles v3 はセクション境界、ディレクトリ参照、タイル区間、既知の座標数とエントリ数を照合する。MBTiles は SQLite の整合性、座標の範囲と重複、タイル本体の有無を検査する。既定ではタイル本体はデコードしない。`--deep` で MVT・MLT を展開してデコードし、失敗時は XYZ（連続区間では先頭）を返す。

## 5. Style 解釈仕様（Mapbox / MapLibre）

### 5.1 参照仕様の要点（prune に必要な範囲）

* `filter` は「一致する feature のみ表示」
* zoom 式は整数 zoom レベルで評価される
* filter 内 `feature-state` はサポートされない
* `minzoom` / `maxzoom` により layer 可視性が決まる
* `layout.visibility` は `visible|none`（MapLibre の記述を正とする）

### 5.2 対象入力

* Style JSON（Mapbox/MapLibre 互換）
* `sources[]` のうち vector source を対象
* style layer が参照する `source-layer` を MVT layer 名に対応付け

### 5.3 可視性判定（レイヤー）

タイル zoom = z に対し、style layer を「可視」とみなす条件（MVP）：

* `layout.visibility != "none"`（未指定は visible 扱い）
* `z >= minzoom` かつ `z < maxzoom`（未指定は上限なし）

拡張（vt-optimizer 互換の方向）：

* paint の opacity 系が常に 0 になる等 “実質不可視” も prune 対象に含める（常時有効）

### 5.4 filter による feature 残存判定

* ある MVT layer（=source-layer）について、zoom z で可視な style layer 群 `S(z)` を集める
* 各 style layer `s` の filter を `F_s` とする（省略時は TRUE）
* feature `f` を残す条件：

  * `OR_{s in S(z)} eval(F_s, f, z) == TRUE`
* `eval` が **UNKNOWN**（未対応式）を返した場合の方針：

  * 既定：UNKNOWN は TRUE と同等に扱う（= 保守的に残す）
  * オプション：`--unknown-filter drop|keep`（既定 keep）

---

## 6. 並列化アーキテクチャ（本線：読取り並列＋単一 writer）

### 6.1 基本構造

* Reader（1スレッド）：入力 DB / アーカイブからタイルを列挙し、ジョブキューへ投入
* Workers（Nスレッド）：decode → prune/simplify → encode の CPU 処理
* Writer（1スレッド）：出力へ順次書き込み（MBTiles は SQLite transaction batching、PMTiles はビルドパイプライン）

ストリーミングのための設計要点：

* **bounded channel**（バックプレッシャ）でメモリ上限を制御
* 出力側が詰まったら入力列挙を抑制
* 変換後タイルの一時保持は最小化（タイル blob を持ち回るだけ）

SQLite については WAL が「reader/writer の同時進行」に寄与し得るため、MBTiles 出力時は WAL を検討・推奨します（実装はオプションまたはデフォルト ON）。([SQLite][2])

### 6.2 代替案（将来/実験）：分割→一時成果物→マージ

* zoom/領域で分割して一時 MBTiles/PMTiles を生成し、最後にマージ
* 仕様上は “選べる設計” の余地を残すが、初期リリースでは `--plan split-merge` として **実験機能** 扱い
* ただし checkpoint/restart や失敗局所化の利点があるため、ADR 側で評価を継続

---

## 7. チェックポイント / 再開（sidecar 状態管理）

### 7.1 形式

* `--checkpoint <path>` で指定
* 形式は **SQLite を推奨**（planet 規模で JSON の追記・肥大化を避けるため）

  * ただし MVP では JSON 実装でも可（互換のため versioned schema を持つ）

### 7.2 収録内容（最低限）

* 入力識別

  * input path / size / mtime（必要なら hash）
  * input format（mbtiles/pmtiles）
* 出力識別

  * output path / format
  * 生成途中の temporary path（安全な原子的置換のため）
* 実行オプションの fingerprint（style の hash を含む）
* 進捗 watermark

  * MBTiles：`(z, x, y_xyz)` の最後に完了したキー、または入力列挙順の rowid
  * PMTiles：tile data セクションの offset、ディレクトリ構築に必要な中間インデックスの進捗
* 統計の中間集計（任意）

  * warning count / skipped count / decode error count

### 7.3 再開条件

* `--resume` 時、fingerprint が一致しない場合は中断（`--force-resume` で上書き可）
* 出力が既に存在する場合は、temporary を優先し、完了時に atomic rename

---

## 8. SDK（Rust crate）仕様

### 8.1 提供形態

* `tile_prune` crate（ライブラリ）
* `vt-optimizer` binary（CLI）
* CLI は SDK を薄く呼ぶだけ（ロジックは SDK に集中）

### 8.2 SDK の主要 API（案）

* `open_reader(input: Path, format: InputFormat) -> TileReader`
* `open_writer(output: Path, format: OutputFormat, options: WriterOptions) -> TileWriter`
* `run_pipeline(reader, writer, pipeline: PipelineOptions) -> RunReport`

主要 trait（差し替え可能性のため）：

* `TileSource`（列挙と read）
* `TileSink`（write）
* `StyleInterpreter`（style→(z,source-layer)->predicate 群）
* `FilterEvaluator`（expression eval）
* `SimplifyEngine`（simplify 実装）

---

## 9. 実装技術選定（言語・主要ライブラリ）

### 9.1 言語

* **Rust**（単一バイナリ、並列・I/O・安全性、クロスプラットフォーム配布に適するため）

### 9.2 主要ライブラリ（推奨）

* CLI: `clap`
* 並列: `rayon`（データ並列の基盤）
* チャネル/バックプレッシャ: `crossbeam-channel`
* SQLite（MBTiles）: `rusqlite` + `bundled`（SQLite 同梱でポータビリティ重視）
* PMTiles v3: `pmtiles` crate（v3 実装）
* Protobuf（MVT decode/encode）: `prost`
* gzip: `flate2`
* ログ/計測: `tracing` + `tracing-subscriber`
* JSON: `serde` + `serde_json`

---

## 10. 互換性（vt-optimizer 準拠点）

* MBTiles のタイル座標・メタデータ取扱いは vt-optimizer に準拠
* `--max-tile-bytes` 超過は警告（処理継続）
* simplify は挙動が変わりすぎない方向（実装速度優先、後で改善）

---

## 11. エラー処理 / フォールトトレランス

* タイル decode 失敗：

  * 既定：警告カウントし、**元タイルをそのまま出力**（変換のみの場合）
  * `--on-decode-error drop|keep|abort`（既定 keep）
* style 解釈失敗：

  * `--style-mode layer+filter` で失敗した場合でも、保守的に「残す」を選べる
* checkpoint：

  * writer が commit した時点で checkpoint を進める（少なくとも “出力に永続化された単位” を境界にする）

---

## 12. 出力レポート（共通）

`RunReport`（CLI では json/ndjson で吐ける）：

* 入力/出力概要（format、tile count、size）
* prune：

  * dropped layers count（by name）
  * dropped features count（by layer）
  * kept ratio
* simplify：

  * vertex reduction ratio（by layer）
* warnings：

  * max-tile-bytes exceeded count
  * decode error count
  * unknown filter count

---

## 13. セキュリティ / 安全性

* 入力はローカルファイルのみ（リモート fetch なし）
* SQLite/PMTiles のパースで panic を避け、エラーは structured に返す
* 任意ファイル上書き事故を避けるため、出力は temporary 生成→atomic rename を原則

---

## 14. 既知の未確定事項（実装しながら詰める）

* filter evaluator の対応範囲の優先順位（最頻出演算子から段階的に）
* PMTiles 出力の “巨大 tileset” における index 構築方式（メモリ常駐 vs 外部インデックス）
* simplify のアルゴリズム差し替え（Topology preserving の扱い）
* split-merge（実験プラン）のマージ戦略・メタデータ統合

---

## 付録A: 仕様参照（読み替えポリシー）

* MBTiles の TMS 反転は、MBTiles で一般に前提とされる（Y を反転する）扱いに合わせる。
* Style filter の意味論（一致 feature のみ表示、整数 zoom、feature-state 非対応）は Mapbox/MapLibre の記述に合わせる。
* PMTiles は v3 を正とし、read-only である点に留意して出力設計を行う。
