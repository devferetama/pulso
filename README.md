# Pulso

Monitor del PC para Windows y macOS, en Rust: panel con gráficos, widget flotante y medidores en la barra de tareas o de menús.

Página de descarga: https://media.ardenivo.com/pulso/ (código en `web/`; sus imágenes salen de `cargo run --release --example capturas -- <carpeta>`, con datos inventados).

## Uso

- **Panel:** clic en el icono de la bandeja o en los medidores, o doble clic en el widget.
- **Widget:** se arrastra con el mouse. Clic derecho abre el menú.
- **Medidores de la barra:** ocupan un espacio libre y nunca tapan iconos. Si no hay espacio, se ocultan. En Ajustes se elige la pantalla.
- **Salir:** clic derecho en el icono de la bandeja. Cerrar el panel no cierra Pulso.

La configuración queda en `pulso.json`, junto al `.exe`. En macOS, en `~/Library/Application Support/Pulso/`.

En macOS, Pulso vive en la barra de menús, sin icono en el Dock. Los medidores se muestran como texto junto a su icono.

## Consumo

Pulso dibuja a lo más 60 cuadros por segundo y Windows le impide usar más de un núcleo (o un cuarto del procesador, si el equipo es chico) y más de 900 MB.
Si se mantiene alto, pasa a modo liviano; si aun así no baja, o si pasa de 500 MB, se cierra solo. Entonces muestra el motivo y deja el detalle en `pulso-error.txt`, junto a la configuración. No envía nada.

Para probarlo: `cargo run --release --features prueba` con `PULSO_PRUEBA` en `repintar`, `recrear`, `cpu`, `memoria` o `panico`.

## Actualizaciones

En Windows, Pulso busca una versión nueva al abrir y cada 6 horas en `/pulso/version.json`. Comprueba el SHA-256 y que el archivo funcione, y lo reemplaza cuando el panel está cerrado. Se puede desactivar en Ajustes. En macOS todavía hay que descargarla de nuevo.

## Desarrollo

```powershell
cargo test
cargo build --profile rapido      # para iterar
cargo build --release             # versión final
cargo run --release --example probe   # imprime las métricas en consola
```

### Versión para macOS

```bash
scripts/mac.sh          # arma Pulso.app, Pulso-mac.zip y un .dmg en target/mac
scripts/mac.sh subir    # además publica el .zip
```

Sirve para Apple Silicon e Intel. Requiere ambos targets de Rust
(`rustup target add aarch64-apple-darwin x86_64-apple-darwin`).

La firma es local (ad hoc): al descargar la app, macOS la bloquea hasta autorizarla en Privacidad y seguridad.
Para evitarlo hay que firmarla con un certificado Developer ID y notarizarla.

| Archivo | Contenido |
|---|---|
| `src/metrics/` | Recolección de cada sistema (Windows: PDH, DXGI, ADL de AMD; macOS: IOKit) |
| `src/sampling.rs` | Ciclo de muestreo y lista de procesos, comunes a ambos |
| `src/model.rs` | Datos compartidos, historial de 1 hora y ajustes |
| `src/panel.rs` | Panel: barra superior, resumen, procesos y ajustes |
| `src/overlay.rs` | Widget y medidores de la barra |
| `src/background.rs` | Windows: proceso siempre activo, con el icono, la barra y el widget |
| `src/raster.rs` | Windows: dibuja la barra y el widget sin cargar el controlador de video |
| `src/link.rs`, `src/panel_app.rs` | Windows: el panel, en un proceso aparte que termina al cerrarlo |
| `src/app.rs` | macOS: todo en un solo proceso |
| `src/charts.rs` | Gráficos |
| `src/platform/` | Ventanas y funciones propias de cada sistema (barra superior, barra de tareas, inicio automático) |

## Límites

- En Windows, la temperatura de la CPU requiere un controlador con permisos de administrador y Pulso no instala ninguno. La muestra mientras Core Temp o AIDA64 (con la memoria compartida activada) estén abiertos.
- En Windows, la temperatura y el ventilador de la GPU salen del controlador de video. Los watts, el reloj y el punto más caliente solo se ven con AMD. Muchas gráficas integradas no informan temperatura.
- En macOS no hay uso de GPU por programa, y la memoria de los procesos del sistema aparece como "–": ambos requieren administrador.
- La memoria por programa suma la compartida entre sus procesos, así que puede superar la del Administrador de tareas.
- La columna E/S incluye toda la entrada y salida del programa, no solo el disco.
