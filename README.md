# Morfin 0.9.0

<p align="center"><img src="assets/morfin.png" width="238" alt="Morfin"></p>

Windows x64 için deneysel PengVIn Vulkan uyarlaması. Windows hizmetleri ve ana sahne Vodka'nın D3D12 altyapısını kullanır. `--play-native` beş küçük ara görüntüyü Vulkan ile çizer ve son görüntüyü PengVIn ile birleştirir. Şehir ve araçların tamamının Vulkan'a taşınması sürüyor.

## Kurulum

1. [Windows x64 FULL](https://github.com/xmorvay/Morfin/releases/download/v0.9.0/morfin-v0.9.0-windows-x64-FULL.zip) arşivindeki **Morfin** klasörünü yeni bir yere çıkartın. 0.8.x kullananlar eski klasörü ve kayıtlarını saklamalı.
2. Klasörün içindeki `MorfinSetup.exe` uygulamasını çalıştırın. Windows'un curl aracını kullanarak D3D12 Agility SDK, SDL3, DLSS ve Streamline dosyalarını üreticilerinden indirir ve SHA-256 değerlerini doğrular. Mevcut bir dosya farklıysa üzerine yazmaz.
3. Yerel 1.0.2.1 oyun klasörünüzü `Morfin.exe` üzerine sürükleyin. Alternatif olarak Morfin klasöründe aşağıdaki komutları çalıştırın.

```powershell
.\Morfin.exe --check-compose
.\Morfin.exe --play-native "D:\Oyun"
```

NVIDIA üzerinde denenen deneysel yol `--play-native` olarak adlandırılır. D3D12 karşılaştırması için `--play`, yalnızca son birleştirmeyi Vulkan'a taşımak için `--play-compose` kullanın. `--play-world` ve `--play-split` geometri testleridir. Oynanış sırasında eksik yüzeyler gösterebilirler.

İlk çalıştırmada shader hazırlığı zaman alabilir. Kullanıcı dosyaları varsayılan olarak `%LOCALAPPDATA%\Morfin\Windows` altında saklanır. Kayıtlarınızı taşımadan önce yedekleyin. Özel klasörler için `LARP_DATA_DIR`, `LARP_CACHE_DIR` ve `LARP_MODS_DIR` desteklenir. Oyun dosyaları, kullanıcı kayıtları ve önbellekler dağıtıma dahil edilmez.

## Ayarlar ve kontroller

- **Esc → Morfin** oyun içi ayarları açar. **F9** performans göstergesini değiştirir.
- Türkçe altyazılar ve [Türkçe Q tuşları](KEYBINDS.txt) paketle gelir.
- `Morfin.exe` parametresiz çalıştırıldığında ayar önizlemesini açar. Elle düzenlemek için `config.example.toml` dosyasını `config.toml` olarak kopyalayın.
- UPDATE paketi 0.9 dizin düzeni ve kurulu çalışma zamanı kütüphaneleri gerektirir. Kurulum yardımcısını ve kişisel ayar dosyalarını içermez.

## Kaynaktan derleme

Windows x64, rustup, Visual Studio C++ derleme araçları ve x64 DXC içeren Windows SDK gerekir. Depodaki Rust sürümünü kullanın. Komutları depo kökünde çalıştırın.

```text
cargo xtask build
cargo xtask runtimes
cargo test --locked -p morfin -p pengvin-vk -p xtask
```

Derleme çıktısı `dist/Morfin` altına yerleşir. Klasör zaten varsa `cargo xtask build --destination <yeni-klasör>` kullanın. İkinci komut için de aynı hedefi verin. `--stage-only` önceden üretilmiş release dosyalarını paketler. Derlemede Python veya PowerShell betiği gerekmez.

| Dizin | İşlev |
|---|---|
| `apps/morfin` | Windows başlatıcısı ve ayarlar |
| `apps/pengvin` | Oyun içi menü, görünürlük ve altyazı uyarlaması |
| `crates` | PengVIn kaynakları ve ortak Vulkan kodu |
| `windows/host` | Vodka tabanlı Windows hizmetleri ve D3D12 |
| `windows/bridge` | Çizim komutları ve grafik API'leri arasında aktarım |
| `xtask` | Rust derleme, dağıtım ve kurulum araçları |

[Kaynaklar ve lisanslar](THIRD-PARTY.md) · [GPL](LICENSE)
