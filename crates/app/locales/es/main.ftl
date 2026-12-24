# SPDX-FileCopyrightText: 2026 The Nimbus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Spanish UI strings. Same ids as locales/en/main.ftl (a test checks it).
# Write { -app-name } for the product name, never the name.

window-title = { -app-name }

## Navigation

nav-back = Atrás
nav-library = Biblioteca
nav-settings = Ajustes
nav-account = Cuenta

## Library

library-title = Biblioteca
library-works = { $count ->
    [one] 1 obra
   *[other] { $count } obras
}
library-empty = Aún no hay nada aquí.
library-scanning = Buscando archivos nuevos…
library-empty-scanning = Buscando archivos en tus carpetas…
library-empty-on-disk = Ninguna obra de esta lista tiene archivos en tus carpetas.
library-empty-signed-out = Inicia sesión para traer tus listas del tracker.
card-episodes = { $count ->
    [one] 1 episodio
   *[other] { $count } episodios
}
card-chapters = { $count ->
    [one] 1 capítulo
   *[other] { $count } capítulos
}
card-not-started = Sin empezar
media-anime = Anime
media-manga = Manga
kind-anime = ANIME
kind-manga = MANGA
lists-status = Estado
lists-mine = Mis listas
lists-new = ＋ Nueva lista
status-current-anime = Viendo
status-current-manga = Leyendo
status-planning = Pendiente
status-paused = En pausa
status-completed = Completado
status-dropped = Abandonado
status-repeating-anime = Volviendo a ver
status-repeating-manga = Releyendo
filter-all = Todo
filter-on-disk = En disco
filter-tracker-only = Solo en el tracker
progress-chapters = Cap. { $done }
progress-chapters-of = Cap. { $done } de { $total }
progress-episodes = Ep. { $done }
progress-episodes-of = Ep. { $done } de { $total }
back-to-library-list = Biblioteca · { $list }

## Activity indicator

activity-title = Actividad
activity-online = En línea
activity-no-connection = Sin conexión
activity-synced = Sincronizado
activity-tracker = Sincronización con el tracker
activity-not-synced-yet = Aún sin sincronizar
activity-not-syncing = Sin sincronizar
activity-signed-out = Sin sesión iniciada
activity-no-tracker = Ningún tracker configurado
activity-syncing = Sincronizando
activity-reading-lists = Leyendo tus listas
activity-to-tracker = { $count ->
    [one] 1 cambio hacia tu tracker
   *[other] { $count } cambios hacia tu tracker
}
activity-offline = Sin conexión
activity-later = { $count ->
    [one] 1 cambio se sincronizará después
   *[other] { $count } cambios se sincronizarán después
}
activity-nothing-waiting = Nada pendiente
activity-failed = Falló la sincronización
activity-see-why = Haz clic para ver por qué
activity-downloading = Descargando { $count }
activity-ago-now = ahora mismo
activity-ago-minutes = hace { $count } min
activity-ago-hours = hace { $count } h
activity-ago-days = { $count ->
    [one] ayer
   *[other] hace { $count } días
}
activity-retry-soon = Se volverá a intentar en un momento.
activity-retry-in = { $count ->
    [one] Se volverá a intentar en 1 minuto.
   *[other] Se volverá a intentar en { $count } minutos.
}
activity-tag-up-to-date = Al día
activity-tag-sending = Enviando { $count }
activity-tag-waiting = { $count } pendientes
activity-tag-failed = Falló
activity-tag-signed-out = Sin sesión
activity-line-idle = Última sincronización: { $when }. Nada pendiente.
activity-line-not-yet = Ninguna sincronización ha terminado desde que se abrió la app.
activity-line-sending = { $count ->
    [one] 1 cambio va de camino a tu tracker.
   *[other] { $count } cambios van de camino a tu tracker.
}
activity-line-reading = Leyendo tus listas del tracker.
activity-line-waiting = { $count ->
    [one] 1 cambio espera a ser enviado.
   *[other] { $count } cambios esperan a ser enviados.
}
activity-line-stopped = La última sincronización se detuvo: { $detail }.
activity-line-offline = Se envía a tu tracker cuando vuelvas a tener conexión.
activity-line-expired = { $count ->
    [0] Tu sesión del tracker ha caducado. Vuelve a iniciar sesión para seguir sincronizando.
    [one] Tu sesión del tracker ha caducado. Vuelve a iniciar sesión para enviar 1 cambio pendiente.
   *[other] Tu sesión del tracker ha caducado. Vuelve a iniciar sesión para enviar { $count } cambios pendientes.
}
activity-line-refused = { $count ->
    [one] Tu tracker rechazó 1 cambio. Se guarda en este dispositivo y ya no se envía.
   *[other] Tu tracker rechazó { $count } cambios. Se guardan en este dispositivo y ya no se envían.
}
activity-line-signed-out = Inicia sesión en tu tracker para sincronizar tu progreso.
activity-line-no-tracker = No hay ningún tracker configurado.
activity-sync-now = Sincronizar ahora
activity-try-again = Reintentar
activity-sign-in = Iniciar sesión
activity-sign-in-again = Volver a iniciar sesión
activity-open-settings = Abrir ajustes
activity-see-changes = Ver cambios
activity-needs-you = { $count ->
    [one] 1 cambio requiere tu decisión
   *[other] { $count } cambios requieren tu decisión
}
activity-review = Revisar
conflict-title = Cambios en los dos lados
conflict-this-device = Este dispositivo
conflict-the-tracker = Tu tracker
conflict-progress-anime = { $count ->
    [0] Ningún episodio visto
    [one] 1 episodio visto
   *[other] { $count } episodios vistos
}
conflict-progress-manga = { $count ->
    [0] Ningún capítulo leído
    [one] 1 capítulo leído
   *[other] { $count } capítulos leídos
}
conflict-changed = Cambiado { $when }
conflict-changed-unknown = Cambiado en un momento desconocido
conflict-keep-device = Quedarme con este dispositivo
conflict-entry-removal = Eliminación
conflict-entry-removed = Quitada aquí
conflict-entry-changed = Cambiada en el tracker
conflict-entry-none = Nada
conflict-entry-on = Activado
conflict-entry-off = Desactivado
conflict-entry-in-list = En esta lista
conflict-entry-not-in-list = Fuera de esta lista
conflict-keep-tracker = Quedarme con el tracker
conflict-later = Más tarde
conflict-removed = Quitado en el tracker
activity-download-left = { $rate } · quedan { $minutes } min
activity-downloads = Descargas
activity-nothing-downloading = No se está descargando nada.
activity-download-meta = { $rate } · { $peers ->
    [one] 1 par
   *[other] { $peers } pares
}
activity-pause = Pausar
activity-resume = Reanudar
activity-loading-covers = Cargando portadas
activity-covers-left = { $count ->
    [one] Falta { $count }
   *[other] Faltan { $count }
}

## Work detail

work-back-tooltip = Volver a { $place } (Alt+←)
work-no-volume = Sin tomo
work-row-on-disk = En disco
work-row-cached = En caché
work-row-find = Buscar publicaciones
work-row-releases = Otras publicaciones
work-row-next-at = Siguiente · { $time }
work-row-streaming = Transmitiendo
work-row-streaming-at = Transmitiendo · { $percent } %
work-play-episode = Reproducir episodio { $number }
work-continue-episode = Continuar episodio { $number }
work-play-failed-not-found = Este episodio ya no está en el disco
work-play-failed-not-playable = Este archivo no se puede reproducir
work-play-failed-player = mpv no pudo reproducir el episodio
work-play-failed-store = No se pudo leer la biblioteca
work-play-failed-stream = No se pudo transmitir el episodio
work-mpv-needed = Se necesita mpv para reproducir vídeo
work-stat-read = capítulos leídos
work-stat-watched = episodios vistos
work-stat-on-disk = { $count ->
    [one] capítulo en disco
   *[other] capítulos en disco
}
work-by-volume = Por tomo
work-all-chapters = Todos los capítulos
work-missing = Esta obra ya no está en la biblioteca.
work-continue = Continuar · { $line }
work-score = Nota: { $score }
work-in-lists = En listas
work-add-to-list = ＋ Añadir a una lista
work-chapters = Capítulos
work-episodes = Episodios
work-chapter = Capítulo { $number }
work-volume = Tomo { $number }
work-episode = Episodio { $number }
work-page = Página { $page }
work-list-title = Título
work-list-aired = Emisión
work-list-released = Publicación
work-jump-episode = Ir al episodio
work-jump-chapter = Ir al capítulo
work-jump-go = Ir
work-range = Rango
work-next-row = Siguiente: { $number }
work-bubble-episode = Ep. { $number }
work-bubble-chapter = Cap. { $number }
work-nothing-on-disk = No hay capítulos en disco. Añade la carpeta que los contiene en Ajustes.
work-no-episodes = No hay episodios que mostrar.
work-no-chapters = No hay capítulos ni tomos que mostrar.
remote-work-loading = Cargando desde el tracker…
remote-work-not-in-lists = Aún no está en tus listas
remote-work-add-planning = ＋ Añadir a Pendiente
remote-work-add-as = Otro estado
remote-work-add-signed-out = Inicia sesión para añadirla a tus listas.
remote-work-add-unconfirmed = Tu cuenta aún no está confirmada: no se pudo conectar con el tracker.
remote-work-add-hidden = Esta obra no se puede añadir con esta cuenta.
remote-work-add-refused = El tracker no la aceptó, así que no está en tus listas.
remote-work-add-failed = No se pudo añadir. Inténtalo de nuevo.
remote-work-synopsis = Sinopsis
remote-work-hidden = Esta obra no se muestra aquí.
remote-work-not-found = El tracker no tiene esta obra.
remote-work-offline = No se pudo conectar con el tracker.
remote-work-retry = Reintentar
remote-work-unavailable = Las fichas de obras necesitan un tracker.
remote-work-failed = No se pudo cargar esta obra.
release-airing = En emisión
release-publishing = En publicación
remote-work-read-more = Leer más
remote-work-read-less = Mostrar menos
remote-work-progress = Ep. { $count }
remote-work-progress-of = { $count } de { $total }
remote-work-tab-overview = Resumen
remote-work-tab-episodes = Episodios
remote-work-tab-chapters = Capítulos
remote-work-tab-characters = Personajes
remote-work-tab-staff = Equipo
remote-work-section-failed = No se pudo cargar esta parte.
remote-work-show-more = Mostrar más
remote-work-view-all = Ver los { $count }
remote-work-tags = Etiquetas
remote-work-show-spoilers = Mostrar spoilers
remote-work-hide-spoilers = Ocultar spoilers
remote-work-related = Obras relacionadas
remote-work-recommendations = Si te gusta esta
cover-row-back = Atrás
cover-row-on = Más
remote-work-trailer = Tráiler
remote-work-airs-in = El episodio { $episode } se emite en { $wait }
remote-work-airs-at = { $weekday } { $day } { $month } a las { $time }, tu hora
remote-work-airs-on = Se emite el { $date }
remote-work-episode-of = Ep. { $episode } de { $total }
remote-work-watched-of = { $done } de { $total } vistos
remote-work-read-of = { $done } de { $total } leídos
remote-work-state-watched = Visto
remote-work-state-read = Leído
remote-work-state-next = Siguiente
remote-work-state-not-aired = Sin emitir
remote-work-state-not-out = Sin publicar
remote-work-no-episodes = El tracker aún no conoce los episodios de esta obra.
remote-work-no-chapters = El tracker aún no sabe cuántos capítulos tiene esta obra.
remote-work-no-characters = El tracker no tiene personajes de esta obra.
remote-work-no-staff = El tracker no tiene el equipo de esta obra.
remote-work-episodes-of = { $count } · { $minutes } min cada uno
remote-work-minutes-each = { $minutes } min cada uno
remote-work-fact-format = Formato
remote-work-fact-episodes = Episodios
remote-work-fact-chapters = Capítulos
remote-work-fact-volumes = Tomos
remote-work-fact-status = Estado
remote-work-fact-aired = Emisión
remote-work-fact-published = Publicación
remote-work-fact-season = Temporada
remote-work-fact-average = Puntuación media
remote-work-fact-mean = Media simple
remote-work-fact-popularity = Popularidad
remote-work-fact-favourites = Favoritos
remote-work-fact-studio = Estudio
remote-work-fact-studios = Estudios
remote-work-fact-producers = Productoras
remote-work-fact-source = Origen
remote-work-fact-genres = Géneros
remote-work-fact-romaji = Rōmaji
remote-work-fact-english = Inglés
remote-work-fact-native = Original
remote-work-fact-synonyms = También conocida como
rank-rated-all-time = Mejor valorada de siempre
rank-popular-all-time = Más popular de siempre
rank-rated-in = Mejor valorada, { $when }
rank-popular-in = Más popular, { $when }
number-group-separator = .
duration-days = { $count ->
    [one] 1 día
   *[other] { $count } días
}
duration-hours = { $count ->
    [one] 1 hora
   *[other] { $count } horas
}
duration-minutes = { $count ->
    [one] 1 minuto
   *[other] { $count } minutos
}
source-original = Original
source-manga = Manga
source-light-novel = Novela ligera
source-visual-novel = Novela visual
source-video-game = Videojuego
source-novel = Novela
source-doujinshi = Doujinshi
source-anime = Anime
source-web-novel = Novela web
source-live-action = Imagen real
source-game = Juego
source-comic = Cómic
source-multimedia = Proyecto multimedia
source-picture-book = Libro ilustrado
source-other = Otro
relation-adaptation = Adaptación
relation-prequel = Precuela
relation-sequel = Secuela
relation-parent = Historia principal
relation-side-story = Historia paralela
relation-character = Mismos personajes
relation-summary = Resumen
relation-alternative = Alternativa
relation-spin-off = Spin-off
relation-source = Original
relation-compilation = Recopilación
relation-contains = Contiene
relation-other = Otra
character-role-main = Principal
character-role-supporting = Secundario
character-role-background = De fondo
release-finished = Finalizada
release-releasing = En curso
release-upcoming = Aún sin estrenar
release-cancelled = Cancelada
release-hiatus = En pausa
meta-episodes = { $count ->
    [one] 1 episodio
   *[other] { $count } episodios
}
meta-volumes = { $count ->
    [one] 1 tomo
   *[other] { $count } tomos
}
meta-chapters = { $count ->
    [one] 1 capítulo
   *[other] { $count } capítulos
}

## Lists

list-new-title = Nueva lista
list-name-placeholder = Para el finde
list-check = Revisar
list-checking = Consultando con tu tracker…
list-confirm = Confirmar
list-applying = Enviando…
list-untitled = Lista sin título
list-error-signed-out = Inicia sesión para cambiar tus listas.
list-error-expired = Tu sesión ha caducado. Vuelve a iniciar sesión para cambiar tus listas.
list-error-offline = No se puede contactar con tu tracker. Inténtalo más tarde.
list-error-exists = Ya existe una lista con ese nombre.
list-error-invalid-name = Usa de 1 a 64 caracteres, sin espacios al principio ni al final.
list-error-backup = No se pudo hacer copia de tus listas, así que no se envió nada.
list-error-account = El tracker respondió por otra cuenta, así que no se envió nada.
list-error-unexpected = El tracker cambió algo más. Revisa tus listas allí.
list-error-changed = Tus listas cambiaron en el tracker desde la revisión. Revísalo otra vez.
list-error-other = No ha funcionado: { $detail }
dialog-cancel = Cancelar
dialog-back = Atrás

## Reader

reader-next-chapter = Siguiente capítulo ›
reader-open-failed = No se puede abrir este capítulo. Puede que el archivo se haya movido o esté dañado.

## Reader view

reader-close = Cerrar
reader-dock = Acoplar junto a la app
reader-dock-resize = Ancho del panel
reader-mini = Encoger a una esquina
reader-next = Siguiente
reader-previous = Anterior
reader-next-page = Página siguiente
reader-mini-page = p. { $page }/{ $count }
reader-expand = Vista completa
reader-mode-single = Una página
reader-mode-spread = Dos páginas
reader-mode-webtoon = Tira
reader-immersive-on = Ocultar las barras
reader-immersive-off = Mostrar las barras
reader-zoom-out = Alejar
reader-zoom-in = Acercar
reader-zoom-percent = { $percent } %
reader-size = Tamaño
reader-size-small = Pequeño
reader-size-medium = Mediano
reader-size-large = Grande
reader-fit-page = Ajustar a la página
reader-fit-width = Ajustar al ancho
reader-fit-height = Ajustar al alto
reader-fit-original = Tamaño original (100 %)
reader-page-of = Página { $page } de { $count }
reader-pages-of = Páginas { $first }–{ $last } de { $count }
reader-loading = Cargando página…
reader-error-title = No se puede mostrar la página { $number }
reader-error-missing = El libro no tiene esa página.
reader-error-too-large = La página es más grande de lo que permite el lector.
reader-error-unsupported = La página está en un formato que el lector no admite.
reader-error-damaged = Los datos de la página están dañados.
reader-error-unreadable = No se pudo leer el archivo.
reader-retry = Reintentar
reader-empty = Este libro no tiene páginas.
reader-skipped = { $count ->
    [one] Se omitió un archivo de esta carpeta.
   *[other] Se omitieron { $count } archivos de esta carpeta.
}

## Settings

settings-title = Ajustes
settings-language = Idioma
choice-system = Predeterminado del sistema
language-en = English
language-es = Español
settings-tracker = Tracker
settings-library = Carpetas de la biblioteca
settings-repack-unsandboxed = Los archivos comprimidos se reempaquetan sin aislamiento
settings-reader = Lector
settings-player = Reproductor
settings-feeds = Fuentes
settings-appearance = Apariencia
settings-about = Acerca de y licencias
settings-sync = Sincronización
settings-pending = { $count ->
    [0] Ningún cambio pendiente
    [one] 1 cambio pendiente
   *[other] { $count } cambios pendientes
}
settings-refused = { $count ->
    [one] 1 cambio que el tracker rechazó
   *[other] { $count } cambios que el tracker rechazó
}
settings-last-error = Último error de sincronización: { $detail }
settings-sync-now = Sincronizar ahora
settings-cache = Datos del tracker guardados
settings-cache-size = Unos { $megabytes } MB en este ordenador
settings-cache-clear = Vaciar caché
reader-mode = Disposición
settings-mode-single = Una página
settings-mode-spread = Doble página
settings-mode-webtoon = Tira webtoon
reader-direction = Orden de páginas
reader-ltr = De izquierda a derecha
reader-rtl = De derecha a izquierda
reader-fit = Ajuste
settings-fit-page = Página entera
settings-fit-width = Ancho
settings-fit-height = Alto
about-version = { -app-name } { $version }
about-licence = Software libre bajo la Licencia Pública General de GNU, versión 3 o posterior.
about-no-sources = { -app-name } no incluye fuentes de contenido. Lee los archivos y las fuentes que añadas tú.
about-third-party = Software de terceros
## Library folders

folders-none = Aún no hay carpetas.
folders-pick = Añadir carpeta…
folders-picker-accept = Añadir
folders-rescan = Volver a buscar
folders-path-placeholder = ~/Libros
folders-add = Añadir
folders-remove = Quitar
folders-remove-confirm = Quitar de la biblioteca
folders-remove-warning = { $path } deja de revisarse y sus obras salen de la biblioteca. El progreso de lectura y los cambios sin sincronizar se conservan, y los archivos se quedan en el disco.
folders-error-not-absolute = Escribe una ruta completa, que empiece por / o ~/.
folders-error-not-a-folder = Ahí no hay ninguna carpeta.
folders-error-already-added = Esa carpeta ya está en la lista.
folders-error-root = El disco entero es demasiado para revisar. Elige la carpeta donde están tus libros.
folders-error-overlaps = Esa carpeta está dentro de una de la lista, o contiene una. Cada libro aparecería dos veces.
folders-error-not-utf8 = El nombre de esa carpeta tiene caracteres que los ajustes no pueden guardar. Cámbiale el nombre y vuelve a añadirla.
folders-error-no-picker = El selector de carpetas del sistema no está disponible. Escribe la ruta abajo.
folders-skipped = { $count ->
    [one] Se omitió 1 archivo: no es un capítulo o no se pudo leer.
   *[other] Se omitieron { $count } archivos: no son capítulos o no se pudieron leer.
}

## First run

first-run-brand = { -app-name }
first-run-welcome = Te damos la bienvenida a { -app-name }
first-run-start = Empezar
first-run-folders = Tu biblioteca
first-run-tracker = Tu tracker
first-run-done = Todo listo
first-run-continue = Continuar
first-run-skip = Ahora no
first-run-finish = Abrir la biblioteca

## Login

login-title = Cuenta del tracker
login-expired = Tu sesión ha caducado. Vuelve a conectar para seguir sincronizando.
login-connect = Conectar
login-use-code = Usar un código
login-open-again = Abrir la página otra vez
login-waiting = Termina de iniciar sesión en el navegador.
login-waiting-code = Pega el código que muestra tu tracker.
login-paste-placeholder = Código o dirección
login-paste-submit = Iniciar sesión
login-checking = Comprobando con tu tracker…
login-confirm-question = ¿Iniciar sesión como { $name }?
login-saving = Guardando tu sesión…
login-signing-out = Cerrando sesión…
login-signed-in = Sesión iniciada como { $name }
login-title-language = Títulos: { $language }
title-language-english = Inglés
title-language-romaji = Romaji
title-language-native = Nativo
login-memory-only = No hay un llavero del sistema disponible, así que esta sesión dura hasta que cierres la aplicación.
login-not-saved = No se guardó; puede que al volver a abrir se cargue una sesión anterior.
login-sign-out = Cerrar sesión
login-not-connected = Sin conectar
login-waiting-title = Esperando a tu tracker
login-unverified-title = Sesión iniciada, sin comprobar
login-error-unavailable = No se puede iniciar sesión: no se pudo abrir la base de datos de la biblioteca o el tracker.
login-error-no-client = Esta versión no puede iniciar sesión de esta forma.
login-error-random = No se pudo empezar a iniciar sesión. Inténtalo de nuevo.
login-error-timeout = El inicio de sesión tardó demasiado. Empieza otra vez.
login-error-not-pending = Llegó un enlace de inicio de sesión, pero aquí no se había empezado ninguno. Se ignoró.
login-error-denied = Tu tracker no permitió el inicio de sesión.
login-error-state = Este enlace no es del inicio de sesión empezado aquí. Se ignoró.
login-error-bad-code = Ese código no es válido.
login-error-bad-link = Esa dirección de inicio de sesión no es válida.
login-error-refused = Tu tracker no aceptó este inicio de sesión. Empieza otra vez.
login-error-offline = No se puede contactar con tu tracker. Inténtalo más tarde.
login-error-other = No funcionó: { $detail }
login-error-sign-out = No se pudo contactar con el llavero del sistema, así que la sesión guardada puede seguir ahí. Por ahora tienes la sesión cerrada.
login-error-sign-out-forgotten = Tampoco se pudo anotar en la base de datos de la biblioteca, así que la app volverá a iniciar sesión la próxima vez que la abras.
login-error-nothing-stored = Sesión cerrada. No hay ningún llavero del sistema en marcha, así que no se guardó nada en este dispositivo.
login-error-sign-in-not-kept = Sesión iniciada por ahora, pero la app no pudo registrarlo: se cerrará la próxima vez que la abras.

## Notices

notice-dismiss = Cerrar
notice-link-rejected = Se rechazó un enlace: { $reason }
link-error-too-long = es demasiado largo.
link-error-bad-character = contiene espacios o caracteres de control.
link-error-wrong-scheme = no es un enlace de esta aplicación.
link-error-unknown-host = apunta a algo que esta aplicación no maneja.
link-error-unexpected-path = tiene una ruta inesperada.

## Home

nav-home = Inicio
nav-schedule = Calendario
nav-search = Buscar
nav-search-keys = Ctrl K
sidebar-collapse = Contraer la barra lateral
sidebar-expand = Expandir la barra lateral
sidebar-toggle-keys = Ctrl B
spotlight-airs-today = El episodio { $episode } se emite hoy a las { $time }
spotlight-behind = { $count ->
    [one] Vas un episodio por detrás
   *[other] Vas { $count } episodios por detrás
}
spotlight-new-chapters = { $count ->
    [one] 1 capítulo nuevo
   *[other] { $count } capítulos nuevos
}
spotlight-next-episode = A continuación: episodio { $number }
spotlight-next-chapter = A continuación: capítulo { $number }
spotlight-details = Detalles
spotlight-play = Reproducir
spotlight-continue-reading = Seguir leyendo
home-week-failed = No se pudieron cargar los horarios de emisión. Se volverán a leer en breve.
home-recent-open = Biblioteca
home-airing = En emisión
home-airing-open = Abrir calendario
home-airing-episode = Ep. { $episode }
home-airing-out = Ya salió el ep. { $episode }
home-airing-in-hours = en { $hours } h { $minutes } min
home-airing-in-minutes = en { $minutes } min
home-airing-ago-minutes = Emitido hace { $minutes } min
home-airing-ago-hours = Emitido hace { $hours } h
home-airing-tomorrow = Mañana { $time }
home-airing-day = { $day } { $time }
home-airing-behind = { $count ->
    [one] 1 pendiente
   *[other] { $count } pendientes
}
home-airing-finale = Final
home-anime-progress = Anime en curso
home-manga-progress = Manga en curso
home-show-all = Ver todo
home-progress-of = { $progress } / { $total }
home-progress-chapter = Cap. { $progress }
home-progress-new = { $count ->
    [one] 1 nuevo
   *[other] { $count } nuevos
}
home-plus-one = +1
home-plus-one-anime = Un episodio más visto
home-plus-one-manga = Un capítulo más leído
home-plus-one-done-anime = Todos los episodios están vistos
home-plus-one-done-manga = Todos los capítulos están leídos
home-section-airing = En emisión
home-section-anime-progress = Anime en curso
home-section-manga-progress = Manga en curso
home-trending = Tendencias ahora
home-trending-open = Ver todo
trending-kind-anime = Anime
trending-kind-manga = Manga
home-empty-title = Aún no hay nada aquí
home-section-trending = Tendencias ahora
home-week = Esta semana
home-week-open = Abrir calendario
home-week-nothing = No se emite nada
home-week-episode = Ep. { $episode } · { $time }
home-today = Hoy
home-recent = Añadido recientemente
home-empty = Las obras de tus carpetas y listas aparecen aquí.
home-customize = Personalizar inicio
home-customize-done = Hecho
home-section-spotlight = Destacados
home-section-this-week = Esta semana
home-section-recently-added = Añadido recientemente
home-section-shown = Visible
home-section-hidden = Oculta
home-move-up = Subir
home-move-down = Bajar
weekday-mon = lun
weekday-tue = mar
weekday-wed = mié
weekday-thu = jue
weekday-fri = vie
weekday-sat = sáb
weekday-sun = dom
schedule-title = Calendario
schedule-scope-mine = Mis listas
schedule-scope-all = Todo
schedule-view-week = Semana
schedule-view-month = Mes
schedule-today = Hoy
schedule-week-range = { $from } – { $until }
schedule-day-month = { $day } { $month }
schedule-day-month-year = { $day } { $month } { $year }
schedule-month-title = { $month } de { $year }
schedule-episode = Episodio { $episode }
schedule-aired = Emitido
schedule-nothing = No se emite nada
schedule-more = +{ $count } más
schedule-loading = Cargando el calendario…
schedule-error = No se pudo cargar el calendario.
schedule-retry = Reintentar
schedule-empty-mine = Nada de tus listas se emite en este periodo.
schedule-empty-all = No se emite nada en este periodo.
schedule-truncated = No se muestran todos los episodios de este periodo: son demasiados para cargarlos.
schedule-show-everything = Ver todo
schedule-sign-in = Iniciar sesión
schedule-this-week = Esta semana
schedule-episode-of = Episodio { $episode } de { $total }
schedule-in-minutes = en { $minutes } min
schedule-in-hours = en { $hours } h { $minutes } min
schedule-in-days = en { $days } d { $hours } h
schedule-premiere = Estreno
schedule-finale = Final
schedule-legend-mine = En tus listas
schedule-premieres = Estrenos
schedule-premiere-at = Estreno · { $day } { $time }
schedule-premiere-add = ＋ Añadir a Pendiente
schedule-premiere-adding = Añadiendo…
schedule-premiere-in = ✓ En { $status }
schedule-episodes = { $count ->
    [one] 1 episodio
   *[other] { $count } episodios
}
schedule-format-all = Todos los formatos
schedule-needs-account-title = Tus listas necesitan una cuenta
month-1 = enero
month-2 = febrero
month-3 = marzo
month-4 = abril
month-5 = mayo
month-6 = junio
month-7 = julio
month-8 = agosto
month-9 = septiembre
month-10 = octubre
month-11 = noviembre
month-12 = diciembre
month-short-1 = ene
month-short-2 = feb
month-short-3 = mar
month-short-4 = abr
month-short-5 = may
month-short-6 = jun
month-short-7 = jul
month-short-8 = ago
month-short-9 = sept
month-short-10 = oct
month-short-11 = nov
month-short-12 = dic

## Command palette

palette-placeholder = Busca en tu biblioteca o escribe adónde ir…
palette-library = Tu biblioteca
palette-tracker = Del tracker
palette-goto = Ir a
palette-nothing = No hay coincidencias.
palette-searching = Buscando en el tracker…
palette-not-in-lists = Aún no está en tus listas
## Discover

nav-discover = Descubrir
discover-title = Descubrir
discover-search = Buscar
discover-search-hint = Buscar en el tracker
discover-names = Géneros y etiquetas
discover-names-genres = Géneros
discover-names-tags = Etiquetas
discover-names-filter = Filtrar géneros y etiquetas
discover-names-clear = Quitar
discover-names-none = Nada coincide
discover-year = Año
discover-year-this = Este año
discover-year-upcoming = Próximos
discover-year-decade = Años { $decade }
discover-season = Temporada
discover-format = Formato
discover-status = Estado
discover-any = Cualquiera
discover-sort = Orden
discover-add-to-list = ＋ Añadir a una lista
discover-in-lists = ✓ En tus listas
discover-sort-trending = Tendencia
discover-sort-popularity = Popularidad
discover-sort-score = Puntuación
discover-sort-newest = Más recientes
discover-sort-title = Título
discover-sort-relevance = Mejor coincidencia
discover-caption-trending = En tendencia ahora
discover-caption-popularity = Lo más popular
discover-caption-score = Las mejor valoradas
discover-caption-newest = Las más recientes primero
discover-caption-title = Por título
discover-caption-relevance = Mejores coincidencias para «{ $text }»
discover-caption-search = «{ $text }»
discover-meta-airing = en emisión
discover-meta-publishing = en publicación
discover-meta-finished = finalizado
discover-meta-upcoming = sin estrenar
discover-meta-cancelled = cancelado
discover-meta-hiatus = en pausa
discover-empty = El tracker no tiene nada para esta lista.
discover-empty-filtered = Nada coincide con estos filtros.
discover-clear-filters = Quitar filtros
discover-hidden = Algunas obras están ocultas por los ajustes de contenido de tu cuenta.
discover-offline = No se pudo conectar con el tracker.
discover-failed = No se pudo cargar esta lista.
discover-unavailable = Descubrir necesita un tracker.
discover-retry = Reintentar
discover-loading-more = Cargando más…
discover-cap = { $count ->
    [one] Se muestra la primera obra.
   *[other] Se muestran las primeras { $count } obras.
}
discover-status-manga = Estado de publicación
discover-more-filters = Más filtros
discover-advanced = Filtros avanzados
discover-country = País de origen
discover-sources = Material de origen
discover-years = Rango de años
discover-episodes = Episodios
discover-duration = Duración
discover-chapters = Capítulos
discover-volumes = Volúmenes
discover-tag-rank = Porcentaje mínimo de etiqueta
discover-range = { $from } – { $to }
discover-range-open = { $from }+
discover-minutes = { $value } min
discover-percent = { $value } %
discover-presence = En mis listas
discover-presence-any = Cualquiera
discover-presence-hide = Ocultar las de mis listas
discover-presence-only = Solo las de mis listas
discover-presence-signed-out = Inicia sesión para filtrar por tus listas.
discover-reset-advanced = Restablecer avanzados
discover-clear-all = Quitar todo
discover-chip-remove = Quitar { $label }
discover-chips-collapsed = { $count ->
    [one] { $count } filtro
   *[other] { $count } filtros
}
discover-chips-fewer = Menos
discover-chip-not-applied = Sin aplicar: no está disponible con los ajustes de contenido de tu cuenta.
discover-chip-not-read = Sin aplicar: no se pudieron leer los géneros y las etiquetas. Inténtalo más tarde.
discover-chip-format = Formato: { $value }
discover-chip-status = Estado: { $value }
discover-chip-country = País: { $value }
discover-chip-source = Origen: { $value }
discover-chip-years = Años { $value }
discover-chip-episodes = Episodios { $value }
discover-chip-duration = Duración { $value }
discover-chip-chapters = Capítulos { $value }
discover-chip-volumes = Volúmenes { $value }
discover-chip-tag-rank = Etiquetas al { $value } % o más
discover-chip-hide-listed = Ocultar las de mis listas
discover-chip-only-listed = Solo las de mis listas
discover-chip-studio = Estudio: { $name }
discover-names-not = sin
discover-names-legend-in = Incluir
discover-names-legend-out = Excluir
discover-caption-studio = Obras de { $name }
discover-caption-studio-loading = Cargando las obras del estudio…
discover-caption-studio-failed = No se pudieron leer todas las obras del estudio
discover-studio-retry = Reintentar
discover-caption-not = sin { $name }
discover-caption-episodes = { $value } episodios
discover-caption-duration = { $value } por episodio
discover-caption-chapters = { $value } capítulos
discover-caption-volumes = { $value } volúmenes
discover-caption-tag-rank = etiquetas al { $value } % o más
discover-caption-country = de { $value }
discover-caption-adapted = adaptada de { $value }
discover-caption-hide-listed = fuera de mis listas
discover-caption-only-listed = en mis listas
country-japan = Japón
country-south-korea = Corea del Sur
country-china = China
country-taiwan = Taiwán
season-name-winter = Invierno
season-name-spring = Primavera
season-name-summer = Verano
season-name-fall = Otoño
season-winter = Invierno { $year }
season-spring = Primavera { $year }
season-summer = Verano { $year }
season-fall = Otoño { $year }
format-tv = TV
format-tv-short = TV corto
format-movie = Película
format-special = Especial
format-ova = OVA
format-ona = ONA
format-music = Videoclip
format-manga = Manga
format-novel = Novela ligera
format-one-shot = One-shot
entry-status = Estado
entry-score = Puntuación
entry-no-score = Sin puntuación
entry-score-clear = Quitar
entry-score-disliked = No me gustó
entry-score-neutral = Normal
entry-score-liked = Me gustó
entry-score-stars = { $count ->
    [one] 1 estrella
   *[other] { $count } estrellas
}
entry-one-less = Uno menos
entry-one-more = Uno más
entry-favourite-on = Quitar de favoritos
entry-favourite-off = Añadir a favoritos
entry-edit = Editar entrada
entry-progress-episode = Ep { $count }
entry-progress-chapter = Cap { $count }
entry-out-of = / { $total }
entry-of-total = de { $total }
entry-more-lists = +{ $count }
entry-hidden-pill = Oculta en las listas de estado
entry-private-pill = Privada
entry-close = Cerrar
entry-section-progress = Progreso
entry-section-dates = Fechas
entry-section-notes = Notas
entry-section-lists = Listas propias
entry-section-visibility = Visibilidad
entry-episodes = Episodios
entry-chapters = Capítulos
entry-volumes = Tomos
entry-rewatches = Veces revista
entry-rereads = Veces releída
entry-start-date = Fecha de inicio
entry-finish-date = Fecha de fin
entry-today = Hoy
entry-date-placeholder = AAAA-MM-DD
entry-date-invalid = No es una fecha: usa AAAA-MM-DD.
entry-lists-none = Aún no hay listas propias de este tipo.
entry-hide = Ocultar en las listas de estado
entry-private = Privada
entry-delete = Eliminar entrada…
entry-save = Guardar
entry-delete-title = ¿Quitar «{ $title }» de tus listas?
entry-delete-body = Esto elimina la entrada en tu tracker: su estado, progreso ({ $progress }), puntuación, fechas, repeticiones, notas y listas propias.
entry-delete-confirm = Eliminar entrada
entry-deleted = «{ $title }» se quitó de tus listas.
entry-undo = Deshacer
entry-blocked-signed-out = Inicia sesión para cambiar tu entrada.
entry-blocked-unconfirmed = Tu cuenta aún no está confirmada: no se pudo contactar con el tracker.
entry-blocked-unavailable = Con este tracker no se pueden cambiar las entradas desde aquí.
entry-blocked-hidden = Tu cuenta oculta las obras para adultos, así que esta entrada no se puede cambiar aquí.
entry-blocked-deleting = Quitada de tus listas. Deshaz para volver a cambiarla.
entry-refused-list-gone = Una lista personalizada ya no existe en el tracker, así que se deshizo.
entry-refused-too-late = Demasiado tarde para deshacer: la entrada ya se quitó.
entry-refused-invalid = Ese valor no encaja en esta entrada.
entry-refused = El tracker no aceptó el cambio, así que se deshizo.
entry-failed = No se pudo enviar el cambio, así que se deshizo.
entry-score-waiting = Aún no se conoce el formato de puntuación: llega con la próxima sincronización.
entry-blocked-not-listed = Ya no está en tus listas, así que no se envió nada.
entry-progress-changed = El progreso cambió a { $tracker } en el tracker desde que abriste esto.
entry-use-tracker = Usar { $count }
entry-keep-mine = Mantener { $count }
entry-favourite = Favorito

## Ajustes → Fuentes

feeds-empty = Todavía no hay fuentes
feeds-add = Añadir fuente
feeds-test = Probar
feeds-edit = Editar
feeds-testing = Probando…
feeds-tag-local-http = http · red local
feeds-tag-off = Desactivada
feeds-kind-rss = RSS
feeds-kind-atom = Atom
feeds-kind-torznab = Torznab
feeds-file-unreadable = El archivo de fuentes no se puede leer. Se deja como está hasta que lo arregles a mano.
feeds-file-too-new = El archivo de fuentes es de una versión más nueva. Se deja como está.
feeds-file-invalid = { $count ->
    [one] 1 fuente del archivo tiene problemas. El archivo se deja como está hasta que lo arregles a mano.
   *[other] { $count } fuentes del archivo tienen problemas. El archivo se deja como está hasta que lo arregles a mano.
}
feeds-add-title = Añadir fuente
feeds-edit-title = Editar fuente
feeds-name = Nombre
feeds-name-placeholder = Mi fuente
feeds-kind = Tipo
feeds-url = Dirección
feeds-url-placeholder = https://feeds.example/search?q={"{"}query{"}"}
feeds-url-plain-http = http sin cifrar: cualquiera en tu red puede leer estas peticiones, clave incluida.
feeds-key = Clave de API
feeds-key-placeholder = Pega la clave
feeds-key-saved = Clave guardada
feeds-key-replace = Cambiar
feeds-key-remove = Quitar
feeds-key-keep = Conservar la clave guardada
feeds-key-memory-only = No hay llavero: la clave se guarda hasta que cierres { -app-name }.
feeds-key-memory-locked = El llavero siguió bloqueado: la clave se guarda hasta que cierres { -app-name }.
feeds-categories = Categorías
feeds-media = Contenido
feeds-enabled = Usar en las búsquedas
feeds-query-placeholder = Texto de búsqueda
feeds-save = Guardar
feeds-remove = Quitar fuente
feeds-remove-confirm = Quitar fuente y clave
feeds-kept = { $count ->
    [one] 1 elemento
   *[other] { $count } elementos
}
feeds-dropped = { $count } descartados
feeds-skipped = { $count } ilegibles
feeds-truncated = Límite de elementos alcanzado
feeds-incomplete = Terminó antes de tiempo
feeds-categories-count = { $count ->
    [one] 1 categoría
   *[other] { $count } categorías
}
feeds-mode-search = Búsqueda
feeds-mode-book = Búsqueda de libros
feeds-mode-tv = Búsqueda de series
feeds-mode-movie = Búsqueda de películas
feeds-mode-music = Búsqueda de música
feeds-caps-error = Categorías no leídas:
feeds-kind-mismatch = La fuente responde como { $kind }, no como { $chosen }.
feeds-kind-switch = Usar { $kind }
feeds-name-error-empty = La fuente necesita un nombre.
feeds-url-error-empty = La fuente necesita una dirección.
feeds-url-error-too-long = La dirección es demasiado larga.
feeds-url-error-character = La dirección tiene espacios o caracteres de control.
feeds-url-error-scheme = La dirección debe empezar por https://
feeds-url-error-placeholder-host = Los marcadores van en la ruta o la consulta, no en el host.
feeds-url-error-credentials = El usuario o la contraseña no van en la dirección. Pon la clave en su campo y escribe {"{"}apikey{"}"}.
feeds-url-error-host = El host o el puerto no son válidos.
feeds-url-error-plain-http = http:// sin cifrar solo sirve para este ordenador o tu red local. Usa https://
feeds-url-error-placeholder = Marcador desconocido. Usa {"{"}query{"}"}, {"{"}season{"}"}, {"{"}episode{"}"}, {"{"}category{"}"} o {"{"}apikey{"}"}.
feeds-url-error-brace = Una llave no tiene pareja.
feeds-url-error-key = La dirección lleva una clave. Ponla en su campo y escribe {"{"}apikey{"}"} en su lugar.
feeds-url-error-category = {"{"}category{"}"} es solo para fuentes Torznab.
feeds-url-error-unsupported = Esta dirección no sirve para una fuente.
feeds-key-error-invalid = Una clave tiene hasta 256 caracteres, sin espacios.
feeds-key-error-corrupt = La clave guardada no es válida. Cámbiala.
feeds-key-error-unavailable = No se puede acceder al llavero.
feeds-key-error-needed = Esta dirección necesita una clave de API.
feeds-error-categories = Demasiadas categorías.
feeds-error-too-many = Hay demasiadas fuentes.
feeds-error-read-only = El archivo de fuentes tiene problemas. Arréglalo a mano primero.
feeds-error-not-found = Esta fuente ya no existe.
feeds-error-failed = Algo falló. Vuelve a intentarlo.
feeds-error-changed = El archivo de fuentes no deja de cambiar. Vuelve a intentarlo.
feeds-error-save = No se pudo escribir el archivo de fuentes.
feeds-error-delete-key = No se puede acceder al llavero, así que se conservaron la fuente y su clave.
feeds-test-error-key = Esta fuente necesita su clave de API.
feeds-test-error-address = No se pudo formar la dirección de la fuente.
feeds-test-error-local = La dirección está en este ordenador o en tu red local.
feeds-test-error-not-local = La dirección no está en este ordenador ni en tu red local.
feeds-test-error-redirect = La fuente redirigió a un sitio al que no puede ir.
feeds-test-error-refused = La fuente denegó el acceso (HTTP { $status }). Revisa su clave.
feeds-test-error-rate-limited = La fuente pide ir más despacio. Vuelve a intentarlo más tarde.
feeds-test-error-status = La fuente respondió con HTTP { $status }.
feeds-test-error-too-large = La respuesta de la fuente es demasiado grande.
feeds-test-error-indexer = El indexador respondió con un error.
feeds-test-error-not-a-feed = La respuesta no es una fuente.
feeds-test-error-timeout = La fuente no respondió a tiempo.
feeds-test-error-unreachable = No se pudo llegar a la fuente.
feeds-test-error-tls = Falló la conexión segura con la fuente.
feeds-test-error-connection = Falló la conexión con la fuente.
feeds-test-error-failed = La fuente falló de forma inesperada.
feeds-test-error-cancelled = La búsqueda se detuvo.

## Descargas: por qué falló una y por qué no se hizo una acción.
download-failed-folder-missing = Se borró su carpeta, así que no se volvió a descargar. Quítala, o añádela de nuevo para empezar otra vez.
download-failed-bad-state = No se pudo leer lo que se guardó de ella. Quítala y añádela de nuevo para empezar otra vez.
download-failed-lost = El motor de descargas ya no la tenía, así que no se volvió a descargar. Quítala, o añádela de nuevo para empezar otra vez.
download-failed-no-space = No había espacio libre suficiente en el disco.
download-failed-engine = El motor de descargas la detuvo.
download-error-no-space = No hay espacio libre suficiente: necesita { $needed } y hay { $available } libres, y deben quedar { $margin } libres.
download-error-already-added = Este torrent ya está en tus descargas.
download-error-in-library = Este torrent ya terminó y está en tu biblioteca: reprodúcelo desde allí.
download-error-not-found = Esa descarga ya no existe.
download-error-feed-gone = La fuente de la que venía se borró o se desactivó, así que no se puede obtener el torrent.
download-error-not-now = Eso no se puede hacer con la descarga tal como está ahora.
download-error-bad-torrent = El torrent está dañado, o no es el que se pidió.
download-error-invalid-selection = Elige al menos un archivo para descargar.
download-error-feed = La fuente no pudo dar el archivo torrent.
download-error-store = La base de datos de la biblioteca no pudo guardar la descarga.
download-error-private-mismatch = El motor de descargas leyó mal si este torrent es privado, así que no se inició: un torrent privado debe quedar fuera de DHT y del intercambio de pares.
download-error-unsupported = Este tipo de torrent no se puede descargar.
download-error-no-peers = No hay a quién pedirle este torrent: no indica ningún tracker, y buscar pares sin uno (DHT) está desactivado.
download-error-metadata-timeout = Los datos del torrent no llegaron en un minuto. Vuelve a intentarlo más tarde.
download-error-cancelled = Cancelado.
download-error-folder = No se pudo usar la carpeta de descargas.
download-error-settings = Los ajustes de red no son válidos.
download-error-engine = El motor de descargas falló. Vuelve a intentarlo.
download-held-folder-unavailable = La carpeta de descargas no está, como cuando su disco no está conectado. Seguirá cuando vuelva la carpeta.
download-held-no-space = No hay espacio libre suficiente para añadir sus archivos a la biblioteca: deben quedar { $margin } libres. Libera espacio; se vuelve a intentar al iniciar de nuevo o cuando lo reintentes.
download-held-not-placed = Todavía no se pudieron añadir sus archivos a la biblioteca. Se vuelve a intentar al iniciar de nuevo o cuando lo reintentes.
download-held-needs-bsdtar = Algunos de sus archivos son RAR, 7z o tar, y hace falta bsdtar para añadirlos a la biblioteca. Instala bsdtar y vuelve a intentarlo.
download-error-folder-unavailable = La carpeta de descargas no está, como cuando su disco no está conectado. Conéctalo y vuelve a intentarlo.
download-failed-files-missing = Se borraron o cambiaron algunos de sus archivos, así que no se volvió a descargar. Quítala, o añádela de nuevo para empezar otra vez.

## Buscar tomos (flujo F3)

work-find-volumes = Buscar tomos
find-title = Buscar tomos
find-close = Cerrar
find-query-placeholder = Texto de búsqueda
find-titles = Títulos
find-search = Buscar
find-searching = Buscando…
find-feed-found = { $count ->
    [one] 1 elemento
   *[other] { $count } elementos
}
find-feed-left-out = { $count } filtrados
find-feed-left-out-capped = { $count }+ filtrados
find-feed-left-query = { $count ->
    [one] 1 sin todas las palabras de la búsqueda
   *[other] { $count } sin todas las palabras de la búsqueda
}
find-feed-left-links = { $count ->
    [one] 1 descartado por las reglas de enlaces
   *[other] { $count } descartados por las reglas de enlaces
}
find-feed-left-unreadable = { $count ->
    [one] 1 sin título ni enlace
   *[other] { $count } sin título ni enlace
}
find-feed-left-capped = Se alcanzó el límite de elementos: el resto no se leyó
find-key-locked = El llavero está bloqueado, así que no se pudo leer la clave de esta fuente.
find-show-weak = { $count ->
    [one] Mostrar 1 coincidencia débil
   *[other] Mostrar { $count } coincidencias débiles
}
find-releases = { $count ->
    [one] 1 publicación
   *[other] { $count } publicaciones
}
find-pick = Descargar
find-kind-extra = Extras
find-kind-special = Especial
find-no-feeds = Aún no hay fuentes
find-feeds-off = Todas las fuentes están desactivadas
find-open-feeds = Abrir fuentes
find-nothing = Ninguna publicación coincide
find-volume = Tomo { $number }
find-volumes = Tomos { $from }–{ $to }
find-chapter = Capítulo { $number }
find-chapters = Capítulos { $from }–{ $to }
find-no-number = Sin tomo ni capítulo
find-new = Nuevo
find-partly-new = { $owned } de { $total } en disco
find-owned = En disco
find-age-today = hoy
find-age-days = { $count ->
    [one] hace 1 día
   *[other] hace { $count } días
}
find-age-months = { $count ->
    [one] hace 1 mes
   *[other] hace { $count } meses
}
find-age-years = { $count ->
    [one] hace 1 año
   *[other] hace { $count } años
}
find-seeders = { $count ->
    [one] 1 semilla
   *[other] { $count } semillas
}
find-leechers = { $count ->
    [one] 1 descargando
   *[other] { $count } descargando
}
find-lang-english = EN
find-lang-japanese = JP
find-lang-raw = Raw
find-lang-spanish = ES
find-lang-french = FR
find-lang-german = DE
find-lang-italian = IT
find-lang-portuguese = PT
find-lang-chinese = ZH
find-lang-korean = KO

## Buscar episodios (flujos G3 y G4)

work-find-episodes = Buscar episodios
find-ep-title = Buscar episodios
find-ep-why-no-release = Ninguna publicación para este episodio
find-ep-why-weak-title = Título sin coincidencia segura
find-ep-why-not-exact = Episodio sin coincidencia segura
find-ep-why-not-regular = No son episodios normales
find-ep-why-not-playable = No se puede reproducir
find-ep-why-few-seeders = Menos semillas de las que pusiste
find-ep-why-no-language = Ninguna publicación en tus idiomas de subtítulos
find-ep-episode-placeholder = Episodio
find-ep-episode = Episodio { $number }
play-untitled = Vídeo
find-ep-episodes = Episodios { $from }–{ $to }
find-ep-season = Temporada { $season }
find-ep-season-episode = Temporada { $season } · Episodio { $number }
find-ep-season-episodes = Temporada { $season } · Episodios { $from }–{ $to }
find-ep-no-number = Sin número de episodio
find-ep-special = Especial
find-ep-ova = OVA
find-ep-movie = Película
find-ep-recap = Resumen
find-ep-batch = Lote
find-ep-watched = Visto
find-ep-watching = Viendo · { $time }
find-ep-likely = Probable
find-ep-ambiguous = Ambiguo
find-ep-reading = Qué episodio
find-ep-download = Descargar
find-ep-play = Reproducir
find-ep-no-feeds = No hay fuentes de anime
find-ep-feeds-off = Todas las fuentes de anime están desactivadas
find-tag-audio = Audio { $lang }
find-tag-dub = Doblaje { $lang }
find-tag-sub = Sub { $lang }
find-tag-dual-audio = Audio dual
find-tag-multi-audio = Multiaudio
find-tag-multi-subs = Multisubs
find-variant-castellano = Castellano
find-variant-latino = Latino
find-variant-brazilian = BR

download-error-root-in-use = Hay descargas que aún usan la carpeta actual. Termínalas o quítalas antes.

## Ajustes → Red y descargas

settings-network = Red y descargas
network-tab-general = General
network-tab-connection = Conexión
network-no-limit = Sin límite
network-where = Dónde van los archivos
network-folder = Carpeta de manga
network-anime-folder = Carpeta de anime
network-folder-error-overlaps-anime = Esa carpeta contiene la carpeta de anime, o está dentro de ella. Elige otra.
network-folder-error-overlaps-manga = Esa carpeta contiene la carpeta de manga, o está dentro de ella. Elige otra.
network-folder-error-overlaps-cache = Esa carpeta contiene la caché de reproducción, o está dentro de ella. Elige otra.
network-folder-change = Cambiar…
network-folder-use = Usar
network-folder-picker-accept = Elegir
network-folder-error-engine = Esa carpeta está dentro de la carpeta propia del motor de descargas.
network-folder-error-system = Es una carpeta del sistema. Elige una carpeta tuya.
network-folder-error-volatile = El sistema vacía esa carpeta por su cuenta. Elige otra.
network-folder-error-not-writable = No se puede escribir en esa carpeta. Elige otra o revisa sus permisos.
network-folder-error-in-use = Hay descargas que aún usan la carpeta actual. Termínalas o quítalas antes.
network-folder-error-failed = No se pudo cambiar la carpeta.
network-seeding = Compartir
network-ratio = Parar al llegar a un ratio de
network-hours = O tras
network-unit-hours = horas
network-speed = Velocidad
network-download = Límite de descarga
network-upload = Límite de subida
network-unit-rate = KiB/s
network-connections = Conexiones
network-listen = Aceptar conexiones entrantes
network-ports = Puertos
network-upnp = Pedir al router que abra el puerto (UPnP)
network-peers = Encontrar pares
network-dht = Encontrar pares sin tracker (DHT)
network-trackers = Pedir pares a los trackers
network-lan = Permitir pares de la red local
network-lan-warning = Los dispositivos de tu red local pueden conectarse a { -app-name }.
network-error-whole = Escribe un número entero.
network-error-rate-high = Supera el límite más alto.
network-error-ratio = Escribe un número como 1 o 1,5.
network-error-ratio-high = El ratio puede ser como mucho 100.
network-error-hours-high = Como mucho 8760 horas, un año.
network-error-port = Escribe un puerto del 1024 al 65535.
network-error-port-order = El último puerto no puede ser menor que el primero.
network-ports-default-in-use = Mientras tanto se usan los puertos { $from }–{ $to }.
network-error-apply = El motor de descargas no aceptó los ajustes nuevos.

## Downloads screen

nav-downloads = Descargas
downloads-title = Descargas
downloads-empty = No hay descargas
downloads-filter-all = Todas { $count }
downloads-filter-active = En curso { $count }
downloads-filter-cache = Caché { $count }
downloads-filter-seeding = Compartiendo { $count }
downloads-filter-done = Terminadas { $count }
downloads-filter-attention = Requieren atención { $count }
downloads-state-metadata = Obteniendo metadatos
downloads-state-queued = En cola
downloads-state-downloading = Descargando
downloads-state-verifying = Comprobando
downloads-state-placing = Añadiendo a la biblioteca
downloads-state-seeding = Compartiendo
downloads-state-done = Terminada
downloads-state-paused = En pausa
downloads-state-failed = Fallida
downloads-state-removed = Quitada
downloads-state-streaming = Reproduciendo
downloads-state-moving = Moviendo a la biblioteca
downloads-cache = Caché
downloads-watched = Visto
downloads-watching = Viendo · { $time }
downloads-episode = Episodio { $number }
downloads-episodes = Episodios { $start }–{ $end }
downloads-percent = { $percent } %
downloads-of = { $have } de { $total }
downloads-down = ↓ { $rate }
downloads-up = ↑ { $rate }
downloads-peers = { $count ->
    [one] 1 par
   *[other] { $count } pares
}
downloads-eta-minutes = quedan { $minutes } min
downloads-eta-hours = quedan { $hours } h
downloads-ratio = Ratio { $ratio }
downloads-ratio-limit = Ratio { $ratio } de { $limit }
downloads-ratio-private = Ratio { $ratio }, sin límite: torrent privado
downloads-seeding-time = { $hours } h compartida
downloads-seeding-time-limit = { $hours } h de { $limit } h
downloads-conflict = Su obra está vinculada a otra entrada del tracker, y el vínculo se dejó como estaba.
downloads-conflict-titles = Su obra está vinculada a { $current } en el tracker, no a { $picked }.
downloads-play = Reproducir
downloads-keep = Conservar
downloads-pause = Pausar
downloads-resume = Reanudar
downloads-stop-seeding = Dejar de compartir
downloads-retry = Reintentar
downloads-open-folder = Abrir carpeta
downloads-open-work = Abrir obra
downloads-keep-link = Mantener el vínculo
downloads-link-picked = Vincular a la entrada de esta descarga
downloads-unlink = Desvincular
downloads-remove = Quitar
downloads-remove-title = ¿Quitar esta descarga?
downloads-remove-library = Borrar también la copia de la biblioteca
downloads-remove-facts = Se borra lo descargado hasta ahora.
downloads-remove-facts-keep = Se borra la copia del motor de descargas; los archivos de la biblioteca se quedan.
downloads-remove-facts-delete = Se borran la copia del motor de descargas y los archivos que añadió a la biblioteca, salvo los cambiados desde entonces.
downloads-remove-facts-done-keep = Los archivos de la biblioteca se quedan.
downloads-remove-facts-done-delete = Se borran los archivos que añadió a la biblioteca, salvo los cambiados desde entonces.
downloads-cancel = Cancelar
downloads-remove-confirm = Quitar
downloads-engine-failed = El motor de descargas no arrancó, así que las descargas no avanzan.
downloads-strays = { $count ->
    [one] Un torrent de la carpeta de descargas no pertenece a ninguna descarga. Está en pausa y se conserva con sus archivos; no se ha borrado nada.
   *[other] { $count } torrents de la carpeta de descargas no pertenecen a ninguna descarga. Están en pausa y se conservan con sus archivos; no se ha borrado nada.
}

## Choosing a torrent's files (flow F3) and the first download (flow F5)

files-title = Elegir archivos
files-close = Cerrar
files-reading = Leyendo el torrent…
files-cancel = Cancelar
files-back = Volver
files-all = Elegir todos
files-none = No elegir ninguno
files-not-readable = No se puede leer
files-needs-bsdtar = Necesita bsdtar
files-selected = { $count ->
    [one] 1 archivo, { $size }
   *[other] { $count } archivos, { $size }
}
files-ignored = { $count ->
    [one] Se ignoró 1 parte de este enlace
   *[other] Se ignoraron { $count } partes de este enlace
}
files-free = { $size } libres
files-download = Descargar
files-unavailable = Las descargas necesitan la base de datos de la biblioteca, que no se pudo abrir.
files-ep-title = Elegir un episodio
files-ep-selected = { $count ->
    [one] 1 episodio · { $size }
   *[other] { $count } episodios · { $size }
}
files-ep-download = { $count ->
    [one] Descargar 1 episodio
   *[other] Descargar { $count } episodios
}
files-ep-play = Reproducir episodio { $number }
files-ep-play-plain = Reproducir
files-ep-chosen = Episodio { $number } · { $size }
files-ep-subtitles = Subtítulos
files-ep-audio = Audio
files-ep-fonts = Fuentes tipográficas
files-ep-font-files = { $count ->
    [one] 1 archivo
   *[other] { $count } archivos
}
files-ep-not-playable = No reproducible
files-ep-next = Siguiente
files-ep-creditless-opening = Opening sin créditos
files-ep-creditless-ending = Ending sin créditos
files-ep-preview = Avance
notice-download-title = Antes de tu primera descarga
notice-download-ip = Los pares y los trackers de cada torrent pueden ver tu dirección IP. { -app-name } no la oculta.
notice-download-seed-both = Cada descarga se comparte hasta una proporción de { $ratio } o { $hours } horas, lo que llegue antes.
notice-download-seed-ratio = Cada descarga se comparte hasta una proporción de { $ratio }.
notice-download-seed-time = Cada descarga se comparte durante { $hours } horas.
notice-download-seed-unlimited = Cada descarga se comparte hasta que la detengas.
notice-download-seed-none = Las descargas no se comparten una vez completas.
notice-download-folder = Los archivos van a { $folder }.
notice-download-network = Ajustes de red
notice-download-continue = Continuar

## Now playing bar

now-playing-play = Reproducir
now-playing-pause = Pausa
now-playing-next = Siguiente episodio
now-playing-stop = Detener
now-playing-small-window = Ventana pequeña
now-playing-mute = Silenciar
now-playing-unmute = Activar el sonido
now-playing-volume = Volumen
now-playing-fullscreen = Pantalla completa
now-playing-leave-fullscreen = Salir de pantalla completa
mini-player = Minirreproductor
mini-player-expand = Ampliar
mini-player-close = Cerrar
now-playing-seek = Posición
now-playing-audio = Audio
now-playing-subtitles = Subtítulos
now-playing-subtitles-off = Desactivados
now-playing-track = Pista { $number }
now-playing-cancel = Cancelar
now-playing-phase-starting = Iniciando
now-playing-phase-metadata = Obteniendo metadatos
now-playing-phase-checking = Comprobando las piezas del disco
now-playing-phase-paused = En pausa
now-playing-phase-connecting = Conectando con pares
now-playing-phase-buffering = Cargando { $buffered } de { $needed } MiB · { $peers ->
    [one] 1 par
   *[other] { $peers } pares
}
now-playing-start-over = Empezar de nuevo · { $seconds }
now-playing-keep = Conservar
now-playing-episode = Episodio { $number }
now-playing-episode-titled = Episodio { $number } · { $title }
now-playing-next-no-release = Ninguna publicación segura para el episodio { $number }
now-playing-buffering = Cargando
now-playing-play-now = Reproducir ya
now-playing-change = Cambiar
now-playing-finding = Buscando una publicación del episodio { $number }
now-playing-finding-any = Buscando una publicación
now-playing-dismiss = Descartar
now-playing-failed-not-found = Este episodio ya no está en el disco
now-playing-failed-not-playable = Este archivo no se puede reproducir
now-playing-failed-player = mpv no pudo reproducir el episodio
now-playing-failed-store = No se pudo leer la biblioteca
now-playing-failed-stream = No se pudo transmitir el episodio
now-playing-failed-slow = El episodio tardó demasiado en empezar
now-playing-failed-no-space = No hay suficiente espacio libre
now-playing-keep-failed = No se pudo conservar el episodio

## Ajustes → Reproductor

player-mpv = mpv
player-mpv-checking = Comprobando…
player-mpv-check-again = Volver a comprobar
player-mpv-not-found = No encontrado
player-mpv-too-old = { $version } · demasiado antiguo
player-mpv-refused = No se puede usar
player-mpv-no-sandbox = Sin aislamiento
player-mpv-change = Cambiar…
player-mpv-choose = Elegir…
player-mpv-error-not-found = Ahí no hay ningún mpv.
player-mpv-error-not-a-program = Ese archivo no es un programa.
player-mpv-error-others-can-change = Otros usuarios pueden cambiar ese archivo o su carpeta. Elige uno que solo tú o el sistema podáis cambiar.
player-mpv-error-set-id = Ese programa se ejecuta con los permisos de otro usuario. Elige otro.
player-mpv-error-no-version = Ese programa no dijo qué versión de mpv es.
player-mpv-error-too-old = Ese mpv es la { $found }. Hace falta la { $needed } o una más nueva.
player-mpv-error-no-sandbox = Este sistema no puede aislar mpv de tus archivos y cuentas, así que no se inicia. Hace falta Linux 7.1 o posterior, o bubblewrap.
player-video = Vídeo
player-video-in-window = En la ventana
player-video-separate = Ventana aparte
player-hwdec = Decodificación por hardware
player-own-config = Usar mi configuración de mpv
player-screenshots = Carpeta de capturas
player-choosing = Elegir publicaciones
player-subtitles = Subtítulos
player-quality = Calidad
player-quality-2160 = 2160p
player-quality-1080 = 1080p
player-quality-720 = 720p
player-min-seeders = Mínimo de semillas
player-always-choose = Dejarme elegir siempre
player-tracks = Pistas
player-audio = Audio
player-show-subtitles = Mostrar subtítulos
player-watching = Al ver
player-watched-at = Cuenta como visto al
player-unit-percent = %
player-auto-next = Reproducir el siguiente episodio
player-keeps = Cuando reproduzco un episodio que no está descargado
player-keeps-cache = Guardarlo en la caché
player-keeps-library = Guardarlo en la biblioteca
player-keeps-ask = Preguntar al terminar
player-add = Añadir
player-lang-chip = { $position } · { $language }
player-lang-en = EN
player-lang-ja = JP
player-lang-raw = Raw
player-lang-es = ES
player-lang-es-castellano = ES Castellano
player-lang-es-latino = ES Latino
player-lang-pt = PT
player-lang-pt-br = PT-BR
player-lang-fr = FR
player-lang-de = DE
player-lang-it = IT
player-lang-zh = ZH
player-lang-ko = KO
player-error-seeders = Escribe un número entero de 0 a 9999.
player-error-watched = Escribe un número entero de 50 a 100.
mpv-needed = Hace falta mpv para reproducir vídeo
mpv-needed-newer = Hace falta un mpv más nuevo para reproducir vídeo
mpv-needed-sandbox = Este sistema no puede reproducir vídeo de forma segura
mpv-needed-found = Encontrado { $version }
mpv-needed-needs = Necesita { $version }
mpv-needed-close = Cerrar
mpv-needed-settings = Abrir ajustes del reproductor
now-playing-keep-ask = ¿Guardar este episodio en tu biblioteca?
now-playing-keep-no = No
migrate-former-running = { $former } sigue abierto. Cierra { $former } y vuelve a abrir { -app-name }.
migrate-failed = { -app-name } no pudo mover tus datos de { $former }: { $error }. No se ha borrado nada. Vuelve a abrir { -app-name } para intentarlo de nuevo.
migrate-another-start = Otro { -app-name } sigue moviendo tus datos de { $former }. Vuelve a abrir { -app-name } dentro de un momento.
