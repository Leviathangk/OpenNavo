## Correcciones

- Los iconos de apps y procesos ya se resuelven en el Monitor del sistema (incluido el panel de la barra de menús), Cortafuegos, Limpieza y Dependencias y conflictos en lugar de iconos genéricos.
- Las actualizaciones de Mac App Store para apps grandes como WPS Office ya no fallan con `E_UNKNOWN: command_output_limit`; las listas de archivos grandes se leen en streaming en lugar de alcanzar el límite de salida del comando.
- El Gestor de iPhone lee batería, almacenamiento y seguridad de forma más fiable mediante una conexión directa al dispositivo, mantiene como desconocidos los valores no leídos en lugar de mostrar 0 % de batería o incluir almacenamiento no comprobado en Datos del sistema, y deja el estado de los certificados raíz de confianza como desconocido hasta leer realmente el almacén de confianza del dispositivo.
- Los paquetes cuya descarga se abre en el Mac App Store ahora muestran etiquetas de Mac App Store y la acción «Descargar en el Mac App Store» en la web y en la app para Mac, en lugar de «Descarga desde la web».
