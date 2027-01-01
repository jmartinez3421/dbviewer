create table clientes (id int primary key, nombre varchar(50) default 'x', datos json, fulltext (nombre));
create table pedidos (id int primary key, cliente_id int, total decimal(10, 2), creado datetime, foreign key (cliente_id) references clientes (id));
create table palabras (value text, type text, name text, status text, date date);
create table `palabras raras` (`order` int, `mi columna` text);
