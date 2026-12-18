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

## Settings

settings-title = Ajustes
settings-scrolling = Desplazamiento
settings-smooth-wheel = Desplazamiento suave con la rueda del ratón
settings-smooth-touchpad = Desplazamiento suave con el panel táctil
settings-language = Idioma
settings-system-motion-reduced = El sistema pide reducir el movimiento, así que por defecto está desactivado.
settings-system-motion-none = El sistema no tiene preferencia de movimiento, así que por defecto está activado.
choice-system = Predeterminado del sistema
choice-on = Activado
choice-off = Desactivado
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
