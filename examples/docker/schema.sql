CREATE TABLE products (
    name text PRIMARY KEY,
    cents integer NOT NULL CHECK (cents >= 0)
);

INSERT INTO products VALUES ('pencil', 250), ('eraser', 199);
