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

Los resultados se agrupan en Artistas, Álbumes, Temas, Podcasts y Episodios.
Enter (A) en un tema lo reproduce con el resto de los temas como cola; en un
álbum o podcast abre sus temas/episodios; en un artista abre su página
(populares y discografía). Esc (B) vuelve atrás. Reproducir listas completas
requiere Soloist.

### Radio, cola e ir al artista

- `e`: radio del tema, artista o álbum seleccionado (o del que suena, en Now Playing).
- `c`: agrega el tema seleccionado a la cola, después del actual.
- Pestaña **Cola**: la cola completa; Enter salta a ese tema.
- `a` / `d`: abre el artista / álbum del tema que suena.

### Playlists y Liked

Las pestañas Playlists y Liked se cargan con la sesión de librespot (no usan la
Web API). Enter en una playlist abre sus temas; arriba de cada lista hay un
"▶ Reproducir" para reproducirla entera. Esc (B) vuelve a la lista de playlists.

### Letra

`l` (o Enter/A en Now Playing) abre la letra a la derecha. Si está sincronizada,
la línea actual se resalta y avanza sola.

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

### Audio con Spotify Soloist (PC)

Spotify dejó de entregar claves de audio a librespot para muchas cuentas
(`error audio key 0 1`). Como alternativa, spoty-tui puede reproducir con
[Spotify Soloist](https://developer.spotify.com/documentation/soloist), el
cliente headless oficial, controlándolo por su API WebSocket local.

1. Bajar Soloist desde la página oficial (no se redistribuye con spoty-tui) y
   dejar el ejecutable en el `PATH`. Requiere PipeWire o PulseAudio y glibc ≥ 2.38.
2. Generar una API key en <https://developer.spotify.com/dashboard/soloist>
   (cuenta Premium) y guardarla:
   `soloist setup-api-key -D ~/.config/spoty-tui/soloist`
3. Activarlo en `config.toml`:

   ```toml
   soloist_bin = "soloist"
   ```

   La key también puede ir en `soloist_api_key = "..."`.
4. La primera vez, elegir el dispositivo `device_name` desde Spotify Connect en
   la app del celular para emparejarlo. Después queda guardado.

Soloist corre como proceso hijo de spoty-tui y loguea en `soloist.log`. Los
builds vencen a los 90 días: hay que bajar uno nuevo.

Las credenciales de librespot quedan en `credentials.json` junto a la config.
Logs en `spoty-tui.log` (mismo directorio).
