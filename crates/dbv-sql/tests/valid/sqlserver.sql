-- Sentencias que SQL Server acepta con las tablas de esquema-sqlserver.sql. El editor no debe marcar nada en ellas.
select * from clientes;
select top 5 id, nombre from dbo.clientes order by id;
select distinct top (5) percent with ties nombre from clientes order by nombre;
select top 1 with ties id from clientes order by nombre;
select c.id, c.nombre n, p.total as t from clientes c inner join pedidos p on p.cliente_id = c.id where p.total > 10 order by n offset 5 rows fetch next 10 rows only;
select [Id], f.[Número], "Importe" from [Facturas] as f where [Id] <> 1;
select total = sum(total), cliente = cliente_id from pedidos group by cliente_id having sum(total) !< 0;
select [order], [mi columna] from [palabras raras] where [order] > 1;
select value, [key], type, name, status, date from palabras where value is not null order by name;
select c.id from clientes c with (nolock), pedidos p with (nolock, index(0)) where c.id = p.cliente_id;
select c.nombre, x.total from clientes c cross apply (select top 1 total from pedidos p where p.cliente_id = c.id order by total) x;
select c.nombre, f.total from clientes c outer apply dbo.primeros(c.id, 3) f;
select c.nombre, f.total from clientes c outer apply dbo.primeros(c.id, 3) as f where f.total > 1 option (recompile, maxdop 1);
select id, nombre from clientes for json path, root('clientes'), include_null_values;
select id, nombre from clientes for xml auto, elements;
select nombre + ',' from clientes for xml path(''), type;
select stuff((select ',' + nombre from clientes for xml path('')), 1, 1, '');
select j.[key], j.value from clientes cross apply openjson(datos) j;
select j.a from openjson('[{"a": 1}]') with (a int '$.a') as j;
select json_value(datos, '$.a'), isnull(nombre, N'ñ'), len(nombre), iif(id > 1, 'x', 'y') from clientes;
select convert(varchar(10), creado, 120), try_convert(int, '1'), cast(total as decimal(10, 2)), try_cast('a' as int), parse('1' as int using 'es-ES') from pedidos;
select dateadd(day, 1, creado), datediff(mi, creado, getdate()), datepart(iso_week, creado), datename(dw, creado) from pedidos;
select creado at time zone 'UTC' at time zone 'Romance Standard Time' from pedidos;
select row_number() over (partition by cliente_id order by total desc) fila, sum(total) over (order by id rows between unbounded preceding and current row) s from pedidos;
select string_agg(nombre, ', ') within group (order by nombre) from clientes;
select case when total > 1 then 'a' else 'b' end tipo, -total, total % 2, ~1, 1 & 2, 1 | 2, 1 ^ 2 from pedidos;
select cliente_id, grouping(cliente_id) from pedidos group by rollup (cliente_id);
select cliente_id, total from pedidos group by grouping sets ((cliente_id), (total), ());
select * from (select cliente_id, total, id from pedidos) p pivot (sum(total) for cliente_id in ([1], [2])) as t;
select u.id, u.que from (select id, total, total t2 from pedidos) p unpivot (valor for que in (total, t2)) u;
select geography::Point(1, 2, 4326).STAsText(), g.Lat from numeros;
select u, n, doble, $identity from numeros, clientes;
select 1 where 1 = 1 union all select 2 except select 3 intersect select 4;
select nombre collate Latin1_General_BIN2 from clientes order by nombre collate Latin1_General_BIN2;
select nombre from clientes where nombre like '[a-c]%' escape '!' and id in (select cliente_id from pedidos) and not exists (select 1 from pedidos);
select @@version, @@rowcount, current_timestamp, system_user, user;
select next value for contador;
select * from historia for system_time as of '2026-01-01' h where h.id = 1;
select id into #copia from clientes;
select * from #copia;
drop table if exists #copia;
with totales as (select cliente_id, sum(total) suma from pedidos group by cliente_id) select c.nombre, t.suma from clientes c left join totales t on t.cliente_id = c.id;
;with n (v) as (select 1 union all select v + 1 from n where v < 5) select v from n option (maxrecursion 10);
insert into clientes (nombre) values (N'a'), (default);
insert clientes (nombre) output inserted.id, inserted.nombre values ('b');
insert into clientes (nombre) select nombre from clientes where id < 0;
insert into pedidos (id) exec ('select 7');
insert into clientes default values;
update clientes set nombre = 'x' where id = 1;
update c set c.nombre = 'x', datos = null from clientes c join pedidos p on p.cliente_id = c.id where p.total > 5;
update top (1) clientes set nombre += 'z' output deleted.nombre, inserted.nombre where id = 1;
delete from pedidos where id = 1;
delete p from pedidos p join clientes c on c.id = p.cliente_id where c.nombre = 'a';
delete top (1) historia output deleted.id;
merge into clientes as c using (select 1 id, 'a' nombre) as n on c.id = n.id when matched and c.nombre <> n.nombre then update set nombre = n.nombre when not matched by target then insert (nombre) values (n.nombre) when not matched by source and c.id < 0 then delete output $action, inserted.id;
truncate table ventas.lineas;
go
declare @id int = 1, @nombre nvarchar(50);
declare @t table (id int primary key, nombre nvarchar(50));
select @nombre = nombre from clientes where id = @id;
insert into @t (id, nombre) select id, nombre from clientes;
select t.id, x.nombre from @t t join @t x on x.id = t.id;
set @id += 1;
if exists (select 1 from @t where id = @id) print 'hay'; else print concat('no hay ', @id);
while @id < 3 begin set @id = @id + 1; if @id = 2 continue; end
exec dbo.cerrar @id = 1;
exec dbo.cerrar 1, @filas = @id output;
execute sp_executesql N'select @a', N'@a int', @a = 1;
go
declare c cursor local fast_forward for select id from clientes;
declare @a int;
open c;
fetch next from c into @a;
while @@fetch_status = 0 begin fetch next from c into @a end
close c;
deallocate c;
go
begin tran
update clientes set nombre = 'y' where id = 1
save transaction punto
rollback transaction punto
commit
select nombre from clientes where id = 1
set nocount on
go
begin try select 1 / 0 end try begin catch select error_message() as mensaje, error_number() end catch
go
sp_who
go
dbo.cerrar 1
go
set identity_insert clientes on;
insert into clientes (id, nombre) values (100, 'c');
set identity_insert clientes off;
alter table clientes add apodo varchar(10) null constraint df_apodo default 'x' with values;
alter table clientes drop constraint df_apodo, column apodo;
grant select, update on clientes to public;
update statistics clientes;
waitfor delay '00:00:00';
raiserror('hola %d', 0, 1, 5) with nowait;
dbcc checkident ('clientes', noreseed) with no_infomsgs;
select id as 'con comillas', nombre "otra" from clientes -- comentario
;
