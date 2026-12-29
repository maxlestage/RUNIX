FROM postgres:18-alpine
# What the database starts with, on a folder that is empty.
COPY schema.sql /docker-entrypoint-initdb.d/
# The server never needs to be root: the image has a user for it.
USER postgres
