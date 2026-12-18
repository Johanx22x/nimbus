# SPDX-FileCopyrightText: 2026 The Teno contributors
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

## Sync

sync-waiting = { $count ->
    [one] 1 cambio pendiente de sincronizar
   *[other] { $count } cambios pendientes de sincronizar
}
sync-refused = { $count ->
    [one] 1 cambio rechazado por el tracker
   *[other] { $count } cambios rechazados por el tracker
}
sync-expired = Vuelve a iniciar sesión para sincronizar

## Work detail

work-missing = Esta obra ya no está en la biblioteca.
work-continue = Continuar · { $line }
work-status = Estado: { $status }
work-score = Nota: { $score }
work-in-lists = En listas
work-add-to-list = ＋ Añadir a una lista
work-read = { $done } / { $total } capítulos leídos
work-watched = { $done } / { $total } episodios vistos
work-on-disk = { $count ->
    [one] 1 capítulo en disco
   *[other] { $count } capítulos en disco
}
work-chapters = Capítulos
work-episodes = Episodios
work-chapter = Capítulo { $number }
work-volume = Tomo { $number }
work-episode = Episodio { $number }
work-read-of = { $done } de { $total }
work-page = Página { $page }
work-nothing-on-disk = No hay capítulos en disco. Añade la carpeta que los contiene en Ajustes.
work-no-episodes = No hay episodios que mostrar.
remote-work-loading = Cargando desde el tracker…
remote-work-not-in-lists = Aún no está en tus listas
remote-work-synopsis = Sinopsis
remote-work-hidden = Esta obra no se muestra aquí.
remote-work-not-found = El tracker no tiene esta obra.
remote-work-offline = No se pudo conectar con el tracker.
remote-work-retry = Reintentar
remote-work-unavailable = Las fichas de obras necesitan un tracker.
remote-work-failed = No se pudo cargar esta obra.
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
list-add-title = Añadir a una lista
list-name-note = Nombre, también visible en tu tracker
list-name-placeholder = Para el finde
list-check = Revisar
list-checking = Consultando con tu tracker…
list-review-note = Esto es exactamente lo que se enviará. Todavía no ha cambiado nada.
list-review-backup = Se hace una copia de tus listas antes del primer cambio.
list-confirm = Confirmar
list-applying = Enviando…
list-pick-note = Elige una lista
list-pick-none = Esta obra ya está en todas tus listas.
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

reader-title = Lector
reader-page = Página { $number }

## Reader view

reader-close = Cerrar
reader-close-glyph = ×
reader-dock = Acoplar
reader-mini = Mini
reader-expand = Vista completa
reader-mode-single = Una página
reader-mode-spread = Dos páginas
reader-mode-webtoon = Tira
reader-fit-width = Ajustar al ancho
reader-fit-height = Ajustar al alto
reader-fit-original = Original
reader-left-glyph = ‹
reader-right-glyph = ›
reader-page-of = { $page } / { $count }
reader-pages-of = { $first }–{ $last } / { $count }
reader-loading = Cargando página…
reader-error-title = No se puede mostrar la página { $number }
reader-error-missing = El libro no tiene esa página.
reader-error-too-large = La página es más grande de lo que permite el lector.
reader-error-unsupported = La página está en un formato que el lector no admite.
reader-error-damaged = Los datos de la página están dañados.
reader-error-unreadable = No se pudo leer el archivo.
reader-error-hint = Las demás páginas se pueden seguir leyendo.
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

## Login

login-title = Cuenta del tracker
login-idle = No hay ningún inicio de sesión en curso.
login-link-received = Ha llegado un enlace de inicio de sesión. Se comprobará cuando el inicio de sesión del tracker esté hecho.
login-discard = Descartar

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
spotlight-continue = Continuar
spotlight-details = Detalles
home-week = Esta semana
home-week-open = Abrir calendario
home-week-nothing = No se emite nada
home-week-episode = Ep. { $episode } · { $time }
home-today = Hoy
home-recent = Añadido recientemente
home-empty = Aún no hay nada aquí. Las obras de tus carpetas y listas aparecen aquí.
home-customize = Personalizar inicio
home-customize-hint = Muestra, oculta y reordena las secciones del inicio.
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
schedule-placeholder = El calendario llegará con los horarios de emisión de tu tracker.

## Command palette

palette-placeholder = Busca en tu biblioteca o escribe adónde ir…
palette-library = Tu biblioteca
palette-tracker = Del tracker
palette-goto = Ir a
palette-nothing = No hay coincidencias.
palette-searching = Buscando en el tracker…
palette-not-in-lists = Aún no está en tus listas
palette-keys = ↑ ↓ mover · Intro abre · Esc cierra

## Discover

nav-discover = Descubrir
discover-title = Descubrir
discover-mode-trending = Tendencias
discover-mode-popular = Populares esta temporada
discover-mode-upcoming-season = Próxima temporada
discover-mode-upcoming = Próximamente
discover-mode-top = Mejor valoradas
discover-sub-trending = Lo más activo en el tracker ahora mismo
discover-sub-popular = Lo más popular de { $season }
discover-sub-upcoming-season = Llega en { $season }, las más esperadas primero
discover-sub-upcoming = Aún sin estrenar, las más esperadas primero
discover-sub-top = Las mejor valoradas de todos los tiempos
discover-genre-all = Todos los géneros
discover-in-list = En tu lista
discover-empty = El tracker no tiene nada para esta lista.
discover-hidden = Algunas obras están ocultas por los ajustes de contenido de tu cuenta.
discover-offline = No se pudo conectar con el tracker.
discover-failed = No se pudo cargar esta lista.
discover-unavailable = Descubrir necesita un tracker.
discover-retry = Reintentar
discover-load-more = Cargar más
discover-loading-more = Cargando más…
discover-cap = { $count ->
    [one] Se muestra la primera obra.
   *[other] Se muestran las primeras { $count } obras.
}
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
