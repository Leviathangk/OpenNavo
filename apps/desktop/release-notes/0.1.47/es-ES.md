## Correcciones

- Se ha corregido que el Control de ventiladores se quedara en «El asistente de ventiladores no responde» o que fallara la reinstalación: ahora la reinstalación espera a que macOS termine de desregistrar el asistente anterior antes de registrarlo de nuevo, distingue correctamente los errores de firma y de disponibilidad, y espera brevemente a que el nuevo asistente arranque.
- Desinstalar un asistente de ventiladores antiguo que rechaza la firma de OpenNavo ya no se bloquea, y las compilaciones sin empaquetar o sin firmar muestran el asistente como no instalado en lugar de instalado pero sin respuesta.
- Los cambios de ajustes de ventiladores y las acciones del asistente realizados mientras otra acción sigue en curso ahora se aplican en orden sin perder cambios en cola, y el estado del asistente se actualiza tras errores relacionados con su estado.
