# TP Audio Router

Bộ xử lý giọng nói (broadcast voice chain) + bộ định tuyến âm thanh 3 phiên cho **tiktokTP** và **LANStream** — thay thế Voicemeeter + VB-Cable + TRUONGPHATDPI mic bridge. Giao diện GPUI Kit tối giản, tiếng Việt, tự động cập nhật.

[Tải bản mới nhất](https://github.com/namhbcf1/tp-audio-router/releases/latest) · [Lịch sử phiên bản](CHANGELOG.md) · [Giấy phép MIT](LICENSE)

## Tải & chạy (1 click)

- Tải **`tp-audio-router.exe`** tại https://github.com/namhbcf1/tp-audio-router/releases/latest (portable, không cần cài đặt) rồi chạy trực tiếp.
- Hoặc trong repo: chạy `Chay-TP-Audio-Router.bat` (dùng `dist\tp-audio-router.exe` đã build).
- Chọn mic → **Lưu**. Cấu hình lưu tại `%APPDATA%\TPAudioRouter\config.json`; cập nhật phiên bản không làm mất cấu hình.
- Chạy kèm 3 phiên LANStream và 3 cửa sổ tiktokTP; router tự mở 3 cổng PCM localhost (mặc định `47611`, `47612`, `47613`).

## Tính năng

- **Mic & voice chain**: chọn thiết bị thu, quét lại, lọc ồn (Cân bằng / Bàn phím / Phòng yên / Ồn nền), tông giọng (Tự nhiên / Ấm / Sáng), noise gate (Tắt / Nhẹ / Vừa / Mạnh), nén giọng (Tắt / Nhẹ / Mạnh), **Chỉ giọng nói** (VAD, chống vỗ tay / kéo ghế), gain mic −12…+20 dB, độ nhạy VAD.
- **3 phiên P1–P3**: trộn PCM 48 kHz stereo float32 từ mic đã xử lý + audio LANStream theo đúng slot; mỗi phiên bật/tắt **Mic**, **LAN** và chỉnh **âm lượng Mic / LAN riêng** (0–200%, bước 10%); đồng hồ đo Mic / LAN / Out; trạng thái kết nối; cổng localhost `port_base + slot`.
- **Cập nhật trong ứng dụng**: tự kiểm tra bản mới ở nền sau khi khởi động; bấm `v1.0.0 · Kiểm tra cập nhật` ở footer để kiểm tra thủ công; khi có bản mới hiện nút **`Cập nhật lên vX`** → tải → xác minh → tự thay exe và khởi động lại.
- **Giao diện**: GPUI Kit 1.1.0, dark, ít chữ; thay đổi được áp dụng trực tiếp, bấm **Lưu** để ghi cấu hình.

## Kiểm thử & build

Yêu cầu: Windows 10/11 x64, Rust stable (MSVC), Visual Studio Build Tools (C++ workload) + Windows SDK.

```powershell
cargo test --lib          # unit tests (bao gồm updater: semver, SHA-256, latest.json, tải loopback, helper thay exe)
.\build.ps1 -Release      # build release -> dist\tp-audio-router.exe
.\dist\tp-audio-router.exe   # hoặc .\Chay-TP-Audio-Router.bat
```

- `build.ps1` tự dùng `tools\gpui-env.ps1` nếu có (helper local riêng của máy build hiện tại, **không commit**); trên máy khác hoặc GitHub Actions chỉ cần toolchain MSVC chuẩn.
- Test mạng (không bắt buộc, cần GitHub): `cargo test --lib -- --ignored live_check_github_release --nocapture`.

## Phát hành & tự động cập nhật

- Workflow [`.github/workflows/release.yml`](.github/workflows/release.yml) chạy trên `windows-latest` khi push tag `v*` hoặc `workflow_dispatch`: `cargo test --lib` → `cargo build --release --locked --bin tp-audio-router` → tạo `dist/tp-audio-router.exe`, `dist/SHA256SUMS.txt`, `dist/latest.json` → upload artifact → tạo GitHub Release.
- Quy trình phát hành: tăng `version` trong `Cargo.toml` → commit → `git tag v1.0.0` → `git push origin v1.0.0`. Tag phải khớp version trong `Cargo.toml` (workflow kiểm tra và dừng nếu lệch).
- Asset phát hành: **`tp-audio-router.exe`** (portable), **`latest.json`**, **`SHA256SUMS.txt`**.
- Manifest: `https://github.com/namhbcf1/tp-audio-router/releases/latest/download/latest.json` gồm `version`, `tag`, `url`, `sha256`, `size`, `notes`. Nếu manifest thiếu hoặc thiếu `sha256`/`size`, updater fallback sang GitHub API `https://api.github.com/repos/namhbcf1/tp-audio-router/releases/latest`.
- Cách hoạt động: kiểm tra manifest (timeout 3,5 s) / API (4,5 s) → so sánh semver → tải bằng WinHTTP (timeout 30 s) về `%LOCALAPPDATA%\TPAudioRouter\update\pending.exe` (ghi `.part` rồi đổi tên) → kiểm tra kích thước, header `MZ`, SHA-256 → khởi chạy helper PowerShell ẩn (UTF-16LE `-EncodedCommand`, an toàn với đường dẫn có dấu / khoảng trắng / nháy) → chờ tiến trình cũ thoát → ghi đè exe hiện tại (retry ~20 s, fallback đổi tên `.old`) → khởi chạy lại → xóa `pending.exe`. Log: `%LOCALAPPDATA%\TPAudioRouter\update\update.log`.
- Khi đã ở bản mới nhất hoặc offline: tự kiểm tra im lặng, không hiện gì; kiểm tra thủ công hiện `Đã là bản mới nhất` / `Không kiểm tra được cập nhật` vài giây.
- Giới hạn: chỉ Windows x64; cần quyền ghi vào thư mục chứa exe (app portable — không đặt trong `Program Files`); mạng/proxy chặn GitHub thì bỏ qua im lặng; exe chưa ký số nên SmartScreen có thể cảnh báo lần đầu.

## Cấu trúc

| Đường dẫn | Vai trò |
|---|---|
| `src/main.rs` | Giao diện GPUI Kit + luồng cập nhật (thread + channel, poll trong vòng refresh 100 ms) |
| `src/updater.rs` | Updater: semver, SHA-256, WinHTTP, helper tự thay exe, unit tests |
| `src/mic.rs`, `src/dsp.rs`, `src/mixer.rs`, `src/shm.rs`, `src/config.rs`, `src/native.rs` | Thu mic, voice chain, mixer 3 phiên, shared memory LANStream, cấu hình |
| `src/lib.rs` | Thư viện dùng chung cho binary, tests và examples |
| `examples/gpui_kit_smoke.rs`, `examples/voice_probe.rs` | Smoke test GPUI Kit, đo thử voice chain |
| `build.ps1`, `Chay-TP-Audio-Router.bat` | Build release và chạy nhanh |
| `.github/workflows/release.yml` | CI phát hành + tạo manifest |

## Ứng dụng đi kèm

- **LANStream** — https://github.com/namhbcf1/lanstream: 3 phiên thu LAN; router đọc PCM ring shared memory `Local\LANStream_VCam_Audio_v1[_p2|_p3]`.
- **tiktokTP**: 3 cửa sổ, mỗi cửa sổ chọn kênh `Router PCM (Mic + LAN Pn)`.

## Giấy phép

MIT — xem [LICENSE](LICENSE).
