# VIctory 4 GB · Dathi Monitor v19

Este panel local permite seguir una ejecución de VIctory, comparar dos registros y exportar las mediciones a CSV. **La meta de 20 FPS equivale a 50 ms por cuadro.** Cambiar la meta mueve la guía de la gráfica. El panel no inicia el juego ni modifica su configuración.

## Abrir el panel

Conserva juntos `index.html`, `dashboard.js`, `parser.js`, `style.css` y `Watch-VIctory.ps1`. Elige el modo que necesites.

| Modo | Cómo usarlo | Qué muestra |
|---|---|---|
| Ejemplo | Abre [index.html](index.html) desde la carpeta descargada. | Siete vistas de mediciones guardadas. Puedes explorar el panel sin ejecutar VIctory. |
| Archivo | Elige **Abrir archivo** y selecciona un `.log` o `.txt`. | Una lectura fija de los últimos 32 MiB del archivo. |
| Seguimiento en el navegador | Elige **Seguir registro** y concede acceso de lectura al archivo. | Lee los cambios aproximadamente cada dos segundos si el navegador admite el selector de archivos en modo local. |
| Seguimiento con PowerShell | Ejecuta el lector de la sección siguiente. | Lee el registro y, si está disponible, consulta la tarjeta NVIDIA. |

### Seguir una partida con PowerShell

En Windows PowerShell 5.1 o PowerShell 7, abre una terminal en esta carpeta. Usa la ruta de un registro de diagnóstico que ya exista y al que VIctory esté escribiendo. En el ejemplo, `stderr.log` es el archivo donde se guardó la salida de error del motor. Sustituye la ruta por la de tu sesión.

```powershell
.\Watch-VIctory.ps1 -Log 'D:\Registros\VIctory\stderr.log'
```

El lector imprime la ruta del panel temporal y lo abre en el navegador predeterminado. Deja la terminal abierta. Si consultas un archivo guardado en esa pestaña, **Volver al directo** recupera el seguimiento del lector. Pulsa **Ctrl+C** en la terminal para detenerlo. Cerrar la pestaña por sí solo deja el proceso en marcha.

| Opción | Efecto |
|---|---|
| `-Log` | Ruta obligatoria del archivo. El lector permite que el motor siga escribiendo en él. |
| `-NoGpu` | Omite la consulta a `nvidia-smi`. Útil para revisar datos históricos o evitar el coste de consultar el controlador. |
| `-NoOpen` | Imprime la ruta de `index.html` sin abrir el navegador. |
| `-Samples 3` | Publica tres actualizaciones y sale. La primera es inmediata. El valor predeterminado, `0`, mantiene el seguimiento hasta interrumpirlo. |
| `-Keep` | Conserva el panel temporal y el último bloque del registro al terminar. |

Para guardar una lectura puntual sin consultar la GPU ni abrir el navegador, utiliza el siguiente comando.

```powershell
.\Watch-VIctory.ps1 -Log 'D:\Registros\VIctory\stderr.log' -NoGpu -NoOpen -Samples 1 -Keep
```

Abre después la ruta impresa. Al detener el lector, el estado puede pasar a **Sin señal** aunque la última lectura siga visible. Si aparece **Registro sin novedades**, el lector responde pero la última medición del motor es antigua. Comprueba que el archivo crece y contiene líneas con fecha y hora, `fps,` y `ms/frame`, o registros `VIctory pulse`. Algunas compilaciones carecen de los contadores de diagnóstico.

## Comparar resultados

1. Abre el registro de referencia y pulsa **Fijar referencia**. Abre después el registro que quieras evaluar. También puedes mantener la serie actual y elegir **Comparar archivo** para cargar la referencia.
2. Usa el selector de métrica y el cursor para examinar un intervalo. **Ver la última** vuelve al extremo más reciente. La referencia se alinea por el final de las series. Verifica que ambas terminan en la misma escena y que tienen un número de dibujos parecido.
3. Compara el mismo recorrido, resolución, escalas, perfil gráfico y estado de las cachés. Separa la carga, la navegación y el barco quieto. Registra otras aplicaciones activas y alterna el orden de las pasadas. Revisa también las imágenes de la escena, en especial las caras y los materiales.
4. **CSV** descarga los resúmenes conservados de la serie actual. El archivo usa marcas UTC, punto y coma como separador y coma decimal. El panel muestra la hora local. El campo **Escena** permite anotar manualmente el recorrido y los ajustes.

**Lancha v17 · 252 s** compara Dathi Build v17 con v14 en los intervalos 31 a 79. Son dos ejecuciones sin capturas con salida de 1280 × 720, escala de renderizado 0,5 y texturas a 0,25 en la RTX 3050 Laptop de 4 GB. La v17 presentó 4.042 cuadros en 252,24 s a **16,02 FPS**. La media por intervalo varió entre 14,84 y 16,77 FPS. Cumplieron el límite de 50 ms 86 de 4.042 cuadros. Se pudieron emparejar 49 lecturas de NVIDIA con los 49 intervalos. La línea azul corresponde a v14, que sirve como referencia histórica. Hay varios cambios de código entre las versiones.

**Recorrido v17 · 160 s** cubre los primeros 30 intervalos tras la carga de las canalizaciones iniciales. Incluye desplazamiento y cambios de plano. La media de este tramo fue de **10,92 FPS**. No se compara con la lancha quieta.

**Lancha v14 · 253 s** abre 49 intervalos con la lancha quieta, del 31 al 79. La salida fue de 1280 × 720 en calidad media con escala interna 0,5 en la RTX 3050 Laptop de 4 GB. La ejecución sin capturas de v14 presentó 3.897 cuadros en 252,96 s, una media de **15,41 FPS**. La velocidad por intervalo varió entre 14,34 y 16,15 FPS. Solo 36 cuadros tardaron 50 ms o menos. Los sensores son mediciones guardadas junto a esa ejecución.

En la vista de v14, la curva azul corresponde a una pasada de v13 con perfilado y cambios A/B, 3.951 cuadros en 253,54 s y **15,58 FPS**. Las dos curvas ilustran la variación y el peso de las mediciones. Los ajustes y la instrumentación variaban entre ejecuciones. Evita atribuir la diferencia a un cambio individual. Selecciona la vista de recorrido para ver el coste de las transiciones de escena.

**Comparación v8** contiene dos pasadas de v8 del **14 de diciembre de 2026** en Windows 11, RTX 3050 Laptop de 4 GB, Ryzen 7 7435HS y 24 GB de RAM. Se usó el perfil medio con salida de 1280 × 720 y escala de renderizado de 0,5. Una pasada activó `VICTORY_TABLED_BITS=1` y la otra lo dejó desactivado. Los primeros 30 intervalos cubren la secuencia común y los 14 siguientes corresponden al barco quieto. Estas mediciones sirven para practicar la comparación y no acreditan el rendimiento de v9.

**Recorrido v9 vs. v8** compara los 30 primeros intervalos de la prueba A/B con v8 sin indicadores. **Bote v9** aísla los 30 siguientes. **Sesión v9** muestra ambos tramos. La prueba de v9 alterna cuatro combinaciones cada seis segundos. Los resúmenes del motor pueden cruzar un cambio de fase. Para evaluar los interruptores usa las fases completas del registro A/B.

**Ver mayor demora** selecciona el intervalo con el mayor tiempo medio por cuadro. La banda de colores indica en qué tramos se excedió la meta. El texto inferior señala la tarea cuyo tiempo cambió más respecto de la referencia o, en su ausencia, del intervalo anterior. Es una pista para investigar la causa.

**Captura PNG** guarda una ficha de 1600 píxeles de ancho y altura variable según los contadores disponibles con la anotación de escena, la hora, la curva de FPS, la comparación y los tiempos del resumen seleccionado. Excluye la imagen del juego, las rutas y los nombres de los registros. Elige los sensores más próximos dentro de ±2,5 segundos del resumen. El panel identifica la versión de la herramienta como Dathi Monitor v19. Anota la compilación del juego en **Escena** si vas a comparar varias versiones.

## Interpretar las cifras

**Hay tres ritmos distintos.** PowerShell publica una actualización aproximadamente cada dos segundos. El pulso, cuando la compilación lo incluye, suele resumir cerca de un segundo. La gráfica utiliza resúmenes del motor que suelen llegar cada cinco segundos. Tres actualizaciones del lector pueden contener el mismo resumen.

| Métrica | Interpretación |
|---|---|
| FPS del intervalo | Cuadros contados divididos por los segundos entre resúmenes. Si falta el contador o la duración, la gráfica usa la tasa anunciada y la identifica al seleccionar la muestra. |
| Tiempo por cuadro | La tarjeta superior convierte la tasa medida a milisegundos con `1000 / FPS`. La última media del motor puede cubrir un periodo más corto. En la comparación de v8, 38 cuadros en 5,656 s dan 6,72 FPS, aunque el motor anunció 8,1 FPS al final. |
| Media ponderada | Suma de cuadros dividida por la suma de segundos de los intervalos medidos en la ventana visible. Mira también cuántos alcanzan la meta. Una media de 20 FPS puede ocultar pausas dentro de un intervalo. |
| Estabilidad y P90 | El P90 de intervalos ordena las medias de cada intervalo. La franja de cuadros cronometrados calcula la parte que tardó 50 ms o menos. El P90 y el máximo de la selección usan las duraciones individuales de ese intervalo. Cambiar la meta conserva el recuento a 50 ms. |
| Indirectos y cómputo | El porcentaje de indirectos usa el total de comandos grabados y omitidos. En cómputo, la barra muestra la parte de llamadas indirectas. El perfil de GPU mide tiempo con marcas de la tarjeta. Son denominadores distintos. |
| Agrupación de comandos | Cuando el motor informa de los lotes, el porcentaje de llamadas de malla evitadas divide los registros anexados por la suma de llamadas emitidas y registros anexados. La vista separa los envíos de comprobación de búferes que se evitaron y las validaciones cubiertas por una espera anterior. Los tres datos dependen de la compilación y sus contadores. |
| Texturas | El presupuesto fijo decide cuándo se admiten nuevas copias. Las actualizaciones de copias existentes pueden superar ese límite. Una pasada que empezó sin espacio no implica que faltara una textura visible. |
| Omisiones | Separa las previstas por el perfil gráfico, las asociadas a compilación y las demás. Revisa el registro para identificar la causa de cada fallo. El recuento de shaders fallidos distingue identificadores vistos en el fragmento leído. |
| Tiempos de cola | La cola vacía durante el envío forma parte del tiempo sin trabajo de VIctory. Si falta el tiempo de espera de pipelines, el panel muestra la espera de lectura de GPU debajo del retorno a CPU, cuando se registra. |
| Preparación, copias, esperas y retorno | Tiempos de tareas del motor en ms por cuadro. Algunas forman parte de otras o se ejecutan en paralelo. Sumarlas contaría tiempo dos veces. |
| Cola GPU ocupada | Estimación del motor de cuánto tiempo había trabajo enviado a la cola. El uso de NVIDIA mide la actividad de la tarjeta completa, incluidas otras aplicaciones. |
| VRAM y presupuesto | El porcentaje del motor divide el uso local por el presupuesto que Windows le asigna en ese momento. La sección NVIDIA indica memoria usada en todo el equipo frente a la capacidad de la tarjeta. Si falta el presupuesto local, la tarjeta superior puede mostrar **VRAM total · NVIDIA** usando una sola lectura a un máximo de 2,5 s del resumen. Sin esa lectura, muestra únicamente lo que informó el motor. Si se supera el presupuesto del motor, se muestra el exceso en MiB. Si NVIDIA anuncia un uso negativo o superior a la capacidad física, se omite ese campo y se conservan los demás sensores. La memoria compartida usa RAM del sistema. |
| Cambio | Valor actual menos referencia. Cuando se muestra un porcentaje relativo, se divide esa diferencia por una referencia positiva. Pasar de 15 a 18 FPS supone +3 FPS y +20 %. Pasar de 80 % a 85 % de ocupación suma 5 puntos porcentuales. |

Los guiones indican datos ausentes. Los sensores provienen de la GPU NVIDIA 0 del equipo donde se ejecuta el lector. Los registros guardados no reconstruyen esos sensores. Si el controlador no informa del consumo, el panel deja ese campo sin valor. Para estimar el coste del panel en tu equipo, repite la misma escena primero sin lector y después con él activo. Al comparar dos versiones del motor, mantén el mismo modo de monitorización en ambas pasadas.

## Límites y privacidad

- El lector trabaja con archivos locales, sin servidor ni envío de registros. Cada sesión crea una carpeta propia en `%TEMP%\victory-monitor-…`. El archivo `feed.js` se sustituye de forma atómica y contiene hasta **512 KiB del registro original** en Base64. La codificación es reversible y puede incluir rutas o nombres privados.
- El panel deduplica los bytes repetidos. Si pierde una actualización, recupera los datos que aún estén dentro de la ventana. Si el registro avanza más de 512 KiB entre lecturas efectivas, se puede perder parte del historial. Para revisar ese tramo, abre el registro original.
- Se admite UTF-8 y se reconoce UTF-16LE o UTF-16BE con marca de orden de bytes. En directo se esperan líneas completas. Se omiten las de más de 65.536 caracteres. El panel conserva hasta 180 resúmenes por serie y muestra los 60 últimos en la gráfica.
- Una salida normal o **Ctrl+C** elimina los archivos temporales del lector salvo que uses `-Keep`. Un cierre forzado puede dejarlos en disco. Antes de compartir datos revisa el contenido del CSV y del registro. El original y los CSV descargados se conservan por separado.

## English summary

Open [index.html](index.html) locally to explore recorded examples or compare two VIctory logs. On Windows, run `.\Watch-VIctory.ps1 -Log 'D:\Logs\stderr.log'` from this folder for live updates. Use `-NoGpu` to skip NVIDIA polling and **Ctrl+C** to stop. The temporary dashboard holds up to 512 KiB of reversible log data. The 20 FPS target corresponds to 50 ms per frame. Compare matching scenes and check how many intervals meet the target. The default view compares 49 stationary intervals of Dathi Build v17 (4042 frames in 252.24 s, 16.02 FPS) with a v14 release run. The 30 route intervals are available separately. Invalid device memory readings are ignored. Windows can report actual use above the DXGI budget.
