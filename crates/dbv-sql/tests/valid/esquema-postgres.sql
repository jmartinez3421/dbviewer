create table clientes (id int primary key, nombre text, datos jsonb);
create table pedidos (id int primary key, cliente_id int references clientes (id), total numeric, creado timestamp);
create table "Facturas" ("Id" int primary key, "Número" text, "Importe" numeric);
create table palabras (value text, key text, type text, name text, status text, date date, "order" int);
create schema ventas;
create table ventas.lineas (id int primary key, pedido_id int);
