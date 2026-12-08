import os

import environ

env = environ.Env()

SECRET_KEY = env("DJANGO_SECRET_KEY")
DEBUG = os.getenv("DJANGO_DEBUG", "false") == "true"
DATABASES = {"default": env.db("DATABASE_URL")}
ALLOWED_HOSTS = os.environ["ALLOWED_HOSTS"].split(",")
