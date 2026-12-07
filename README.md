# rustyfiles (Port nativo a Linux — GPUI)

Port del gestor de archivos **rustyfiles** a Linux utilizando **GPUI**, manteniendo aislada la lógica específica de Windows mediante compilación condicional (`#[cfg(not(windows))]` / `#[cfg(windows)]`) y conservando los módulos portables del workspace.

## Estado actual (`port/linux`)

- **Compilación offline:** Compila sin errores en Linux con `cargo check` y `cargo build --release` (`rustc 1.100.1`), sin modificar el comportamiento previsto para Windows.
- **Interfaz en español:** Pestañas, barra de navegación con migas de pan, barra de comandos, panel lateral (*Acceso rápido*, *Este equipo*, *Accesos rápidos*), filtro rápido, vista previa, barra de estado, diálogos y mensajes de error en español.
- **Tema y vistas:** Tema oscuro de alta densidad (`#0c0c0c`–`#1b1b1b` con acento `#0078D4`) y alternancia en caliente a tema claro, vista de detalles ordenable y cuadrícula de tarjetas (`120×128`) con iconos diferenciados por tipo.
- **Miniaturas y vista previa:** Carga y caché de miniaturas en segundo plano (`rf-win::thumbs`, decodificadores de imagen/SVG y respaldos de `rf-win::look`), más panel lateral de vista previa con propiedades y primeras líneas de texto.
- **Operaciones de archivos y navegación:** Pestañas (`Ctrl+T`, `Ctrl+W`, `Ctrl+Tab`), doble panel (`F3`), copia/movimiento entre paneles (`F5`, `F6`), portapapeles (`Ctrl+C`, `Ctrl+X`, `Ctrl+V`), renombrado (`F2`), nueva carpeta (`Ctrl+Shift+N`), papelera FreeDesktop (`Delete`), borrado permanente (`Shift+Delete`), terminal (`F4` / `Ctrl+Shift+T`) y navegación/extracción de comprimidos (`F7`) vía `rf-archive`.

## Compilación y ejecución en Linux

```bash
/home/osvaldo/.cargo/bin/cargo check --offline -p rf-app
/home/osvaldo/.cargo/bin/cargo build --offline --release -p rf-app
DISPLAY=:0 ./target/release/rf-app "$HOME"
```

## Pendientes

- Ajustes finos de paridad visual y contraste en uso diario frente a la referencia oscura original.
- Revisión del aviso de `.SystemUIFont` en X11/GPUI y pruebas en casos borde (unidades montadas y comprimidos).


<img width="1440" height="880" alt="imagen" src="https://github.com/user-attachments/assets/e5e83cd3-3ebb-4e76-8e8d-c0432f1cb033" />

