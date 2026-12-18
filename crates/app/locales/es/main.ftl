# SPDX-FileCopyrightText: 2026 The Teno contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Spanish UI strings. Same ids as locales/en/main.ftl (a test checks it).
# Write { -app-name } for the product name, never the name.

window-title = { -app-name }

## Navigation

nav-back = Atrás
nav-forward = Adelante
nav-library = Biblioteca
nav-settings = Ajustes
nav-account = Cuenta

## Library

library-title = Biblioteca
library-hint = Entradas de muestra hasta que la biblioteca esté hecha.
library-item = Obra { $number }

## Work detail

work-title = Obra { $number }
work-placeholder = Aquí aparecerán los detalles de la obra.
work-read = Leer

## Reader

reader-title = Obra { $number }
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
