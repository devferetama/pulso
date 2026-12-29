# Pulso

Monitor del PC para Windows, en Rust: panel con gráficos, widget flotante y medidores en la barra de tareas.

La versión para macOS está en pausa: el código compila en revisión (`cargo check`), pero aún no se ha ejecutado en un Mac.
Para probarla ahí: `cargo run --release`. `scripts/mac.sh` arma `Pulso.app` y `scripts/mac.sh subir` la publica.

Página de descarga: https://media.ardenivo.com/pulso/ (código en `web/`; sus imágenes salen de `cargo run --release --example capturas -- <carpeta>`, con datos inventados).

## Uso

- **Panel:** clic en el icono de la bandeja o en los medidores, o doble clic en el widget.
- **Widget:** se arrastra con el mouse. Clic derecho abre el menú.
- **Medidores de la barra:** ocupan un espacio libre y nunca tapan iconos. Si no hay espacio, se ocultan. En Ajustes se elige la pantalla.
- **Salir:** clic derecho en el icono de la bandeja. Cerrar el panel no cierra Pulso.

La configuración queda en `pulso.json`, junto al `.exe`.

## Desarrollo

```powershell
cargo test
cargo build --profile rapido      # para iterar
cargo build --release             # versión final
cargo run --release --example probe   # imprime las métricas en consola
```

| Archivo | Contenido |
|---|---|
| `src/metrics/` | Recolección de cada sistema (Windows: PDH, DXGI, ADL de AMD; macOS: IOKit) |
| `src/sampling.rs` | Ciclo de muestreo y lista de procesos, comunes a ambos |
| `src/model.rs` | Datos compartidos, historial de 1 hora y ajustes |
| `src/panel.rs` | Panel: barra superior, resumen, procesos y ajustes |
| `src/overlay.rs` | Widget y medidores de la barra |
| `src/charts.rs` | Gráficos |
| `src/platform/` | Ventanas y funciones propias de cada sistema (barra superior, barra de tareas, inicio automático) |

## Límites

- La temperatura de la CPU requiere un controlador con permisos de administrador; no se muestra.
- Los sensores de la GPU (temperatura, watts, ventilador) solo funcionan con AMD. En otras marcas se ven uso y VRAM.
- La memoria por programa suma la compartida entre sus procesos, así que puede superar la del Administrador de tareas.
- La columna E/S incluye toda la entrada y salida del programa, no solo el disco.
