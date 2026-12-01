# spoty-tui

Cliente de Spotify para terminal (TUI), con un solo código base para:

- **Fedora x86_64** (PC): binario `target/release/spoty-tui`.
- **muOS aarch64** (Anbernic RG40XX H, Allwinner H700): `.muxapp` instalable desde
  el Archive Manager; la TUI corre dentro de `muterm` (terminal integrada de muOS)
  y los botones se mapean con gptokeyb.

## Requisitos

- Cuenta Spotify **Premium** (la reproducción usa librespot; no hay modo gratuito).
- Para la Web API (búsqueda, playlists, favoritos): `client_id` y `client_secret`
  de una app creada en <https://developer.spotify.com/dashboard>.

## Build Fedora

```sh
cargo build --release
./target/release/spoty-tui
```

## Build muOS (.muxapp)

```sh
./device/muos/build-muxapp.sh 0.1.0
```

Genera `spoty-tui-0.1.0.muxapp`. Copiarlo a `/mnt/mmc/ARCHIVE` en la SD y
extraerlo desde **Applications → Archive Manager**. Se lanza desde el menú
**Applications**.

## Controles

| Tecla (PC) | Botón (muOS) | Acción |
|---|---|---|
| ↑/↓ o j/k | D-pad ↑/↓ | navegar |
| Enter | A | seleccionar / reproducir |
| s o / | Y | buscar (abre el campo de búsqueda) |
| Espacio | X | play/pause |
| n / p | R1 / L1 | pista siguiente / anterior |
| ←/→ o +/- | D-pad ←/→, L2/R2 | volumen |
| Tab | Select | cambiar de pestaña |
| Esc | B | cancelar / borrar |
| q | Start | salir |

### Búsqueda

La búsqueda usa el token de la sesión de Spotify ya iniciada, así que no hace
falta configurar nada. `client_id`/`client_secret` son opcionales: sirven de
respaldo si el token de la sesión falla.

En muOS aparece un **teclado en pantalla**: el D-pad mueve, A escribe la tecla,
B borra (con el campo vacío lo cierra), X agrega un espacio e Y lanza la búsqueda.
Se activa solo en muOS; en la PC se fuerza con `SPOTY_OSK=1` (o se apaga con `SPOTY_OSK=0`).

## Configuración

`~/.config/spoty-tui/config.toml` (en muOS: `MUOS/application/spoty-tui/data/`):

```toml
device_name = "spoty-tui"
bitrate = 320
alsa_device = "default"
initial_volume = 80
# Web API (opcional: respaldo para la búsqueda)
client_id = "..."
client_secret = "..."
```

Las credenciales de librespot quedan en `credentials.json` junto a la config.
Logs en `spoty-tui.log` (mismo directorio).
