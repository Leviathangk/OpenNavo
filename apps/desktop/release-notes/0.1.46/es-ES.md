## Mejoras

- El Gestor de iPhone ahora lee fotos, archivos compartidos de apps y registros de fallos mediante el servicio de archivos nativo del dispositivo (con herramientas auxiliares como respaldo), lo que reduce arranques repetidos de procesos auxiliares y escaneos USB duplicados. El escaneo de fotos y la carga de carpetas compartidas muestran indicadores dedicados, y Archivos compartidos solo se carga al abrir su pestaña.
- La limpieza mantiene un único escaneo profundo en curso, desactiva Limpiar y Volver a escanear mientras se escanea, deja de reintentar automáticamente tras un fallo y actualiza el plan de limpieza al terminar. Su diálogo de confirmación enfoca Cancelar primero y no se puede cerrar mientras se envía la solicitud de limpieza.
- Las ventanas de confirmación para solicitudes de apps de IA, enlaces web y acciones destructivas ahora aparecen centradas en la pantalla de la ventana principal y por encima de apps en pantalla completa; el botón Permitir solo se activa cuando la ventana se ha mostrado y ha recibido el foco.
- El historial de versiones ahora identifica las versiones obtenidas desde la API de lanzamientos oficial de una app.

## Correcciones

- Las vistas previas de fotos y vídeos ahora verifican que los archivos descargados sean medios reales, ejecutan las utilidades de vista previa de macOS en una sandbox restringida y ajustan los tiempos de transferencia para archivos grandes en conexiones Wi‑Fi o USB 2.0 más lentas.
- Las carpetas compartidas ya no aparecen vacías mientras cargan; los pares de Live Photo y archivos asociados se conservan si falla la consulta de un archivo, y las carpetas ilegibles o transferencias interrumpidas muestran un error en lugar de una lista de limpieza incompleta.
- Las direcciones de espejo personalizadas ahora deben usar HTTPS. Al actualizar se eliminan las entradas HTTP antiguas y un espejo activo inseguro vuelve al oficial; la instalación de Homebrew ahora prueba primero el instalador oficial y solo recurre al espejo configurado si falla.
- El archivado de registros de fallos ahora prefiere el servicio nativo del dispositivo (con respaldo de herramienta auxiliar), evita volver a copiar registros ya archivados y no modifica los registros del dispositivo.
- Se eliminaron permisos amplios de rutas de archivos de la ventana principal y las ventanas auxiliares transitorias quedan excluidas de la restauración guardada de posición y tamaño.
